//! Unit tests against a tiny font assembled in memory, so that they run on
//! any machine. `tests/system_fonts.rs` covers real font files.

use crate::*;

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn bei16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// A simple glyph from contours of (x, y, on-curve) points.
fn simple_glyph(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
    let points: Vec<_> = contours.iter().flat_map(|c| c.iter().copied()).collect();
    let mut g = Vec::new();
    bei16(&mut g, contours.len() as i16);
    for pick in [
        points.iter().map(|p| p.0).min(),
        points.iter().map(|p| p.1).min(),
        points.iter().map(|p| p.0).max(),
        points.iter().map(|p| p.1).max(),
    ] {
        bei16(&mut g, pick.unwrap());
    }
    let mut end = 0u16;
    for c in contours {
        end += c.len() as u16;
        be16(&mut g, end - 1);
    }
    be16(&mut g, 0);
    g.extend(points.iter().map(|p| u8::from(p.2)));
    let mut prev = 0;
    for p in &points {
        bei16(&mut g, p.0 - prev);
        prev = p.0;
    }
    prev = 0;
    for p in &points {
        bei16(&mut g, p.1 - prev);
        prev = p.1;
    }
    if g.len() % 2 == 1 {
        g.push(0);
    }
    g
}

/// A composite glyph: (glyph, dx, dy, uniform scale) components.
fn composite_glyph(parts: &[(u16, i16, i16, f32)]) -> Vec<u8> {
    let mut g = Vec::new();
    bei16(&mut g, -1);
    for v in [0i16, 0, 1000, 1000] {
        bei16(&mut g, v);
    }
    for (i, &(glyph, dx, dy, scale)) in parts.iter().enumerate() {
        let more = if i + 1 < parts.len() { 0x20 } else { 0 };
        be16(&mut g, 0x0001 | 0x0002 | 0x0008 | more);
        be16(&mut g, glyph);
        bei16(&mut g, dx);
        bei16(&mut g, dy);
        bei16(&mut g, (scale * 16384.0) as i16);
    }
    g
}

const SQUARE: &[(i16, i16, bool)] = &[
    (0, 0, true),
    (0, 700, true),
    (500, 700, true),
    (500, 0, true),
];

/// Glyphs: 0 missing (square), 1 space, 2 'A'/'a'..'z' (square), 3 'B'
/// (a blob with curves), 4 'C' (composite of 2 and 3), 5 '-'.
/// 1000 units per em, every advance 600 except the space's 300.
fn test_font_with(glyphs: &[Vec<u8>]) -> Vec<u8> {
    let count = glyphs.len() as u16;
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    let mut maxp = vec![0u8; 32];
    maxp[4..6].copy_from_slice(&count.to_be_bytes());
    let mut hmtx = Vec::new();
    for g in 0..count {
        be16(&mut hmtx, if g == 1 { 300 } else { 600 });
        be16(&mut hmtx, 0);
    }
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for g in glyphs {
        be16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
    }
    be16(&mut loca, (glyf.len() / 2) as u16);

    // cmap format 4: ' ', '-', 'A'..'C' by delta, 'a'..'z' through the glyph
    // id array, and the mandatory end segment.
    let segments: [(u16, u16, u16, bool); 5] = [
        (0x20, 0x20, 1u16.wrapping_sub(0x20), false),
        (0x2D, 0x2D, 5u16.wrapping_sub(0x2D), false),
        (0x41, 0x43, 2u16.wrapping_sub(0x41), false),
        (0x61, 0x7A, 0, true),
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
    for _ in 0..26 {
        be16(&mut sub, 2);
    }
    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);

    let mut kern = Vec::new();
    for v in [0u16, 1, 0, 20, 1, 1, 0, 0, 0] {
        be16(&mut kern, v);
    }
    be16(&mut kern, 2);
    be16(&mut kern, 3);
    bei16(&mut kern, -100);

    let tables: [(&[u8; 4], Vec<u8>); 8] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"kern", kern),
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

fn test_font() -> Vec<u8> {
    let blob: &[(i16, i16, bool)] = &[
        (0, 0, true),
        (0, 600, true),
        (300, 900, false),
        (600, 600, true),
        (600, 0, true),
    ];
    test_font_with(&[
        simple_glyph(&[SQUARE]),
        Vec::new(),
        simple_glyph(&[SQUARE]),
        simple_glyph(&[blob]),
        composite_glyph(&[(2, 0, 0, 1.0), (3, 100, 200, 0.5)]),
        simple_glyph(&[&[
            (50, 300, true),
            (50, 400, true),
            (450, 400, true),
            (450, 300, true),
        ]]),
    ])
}

fn library() -> (FontLibrary, FaceId) {
    let mut fonts = FontLibrary::new();
    let id = fonts.load(test_font()).unwrap();
    (fonts, id)
}

#[test]
fn parses_tables_and_answers_queries() {
    let face = Face::parse(test_font()).unwrap();
    assert_eq!(face.units_per_em(), 1000);
    assert_eq!(face.glyph_count(), 6);
    assert_eq!(face.glyph('A'), Some(GlyphId(2)));
    assert_eq!(face.glyph('C'), Some(GlyphId(4)));
    assert_eq!(
        face.glyph('q'),
        Some(GlyphId(2)),
        "through the glyph id array"
    );
    assert_eq!(face.glyph(' '), Some(GlyphId(1)));
    assert_eq!(face.glyph('!'), None);
    assert_eq!(face.glyph('\u{1F600}'), None);
    assert_eq!(face.advance(GlyphId(1)), 300.0);
    assert_eq!(face.advance(GlyphId(99)), 0.0);
    assert_eq!(face.kerning(GlyphId(2), GlyphId(3)), -100.0);
    assert_eq!(
        face.kerning(GlyphId(2), GlyphId(3)),
        -100.0,
        "the cached answer"
    );
    assert_eq!(face.kerning(GlyphId(3), GlyphId(2)), 0.0);
    let lm = face.line_metrics(20.0);
    assert!((lm.ascent - 16.0).abs() < 1e-4 && (lm.descent - 4.0).abs() < 1e-4);
    assert!((lm.line_height - 20.0).abs() < 1e-4);

    let mut outline = Outline::new();
    face.outline(GlyphId(1), &mut outline).unwrap();
    assert!(outline.is_empty());
    face.outline(GlyphId(3), &mut outline).unwrap();
    assert!(
        outline
            .segments
            .iter()
            .any(|s| matches!(s, Segment::Quad(..)))
    );
    // The composite: the square as is, the blob at half size moved by (100, 200).
    face.outline(GlyphId(4), &mut outline).unwrap();
    assert_eq!(outline.contour_ends.len(), 2);
    let b = outline.bounds().unwrap();
    assert_eq!(
        (b.x_min, b.y_min, b.x_max, b.y_max),
        (0.0, 0.0, 500.0, 700.0)
    );
    let second = &outline.segments[outline.contour_ends[0] as usize..];
    assert_eq!(second[0].start(), Point::new(100.0, 200.0));
    assert!(matches!(
        face.outline(GlyphId(6), &mut outline),
        Err(FontError::GlyphOutOfRange)
    ));
}

/// A composite glyph of one component: `glyph` moved by (`dx`, `dy`) and
/// transformed by the 2x2 matrix `[xscale, scale01, scale10, yscale]`
/// (`x' = xscale x + scale10 y`, `y' = scale01 x + yscale y`), with `flags`
/// added to the component's own.
fn transformed_component(glyph: u16, flags: u16, dx: i16, dy: i16, m: [f32; 4]) -> Vec<u8> {
    let mut g = Vec::new();
    bei16(&mut g, -1);
    for v in [-1000i16, -1000, 1000, 1000] {
        bei16(&mut g, v);
    }
    be16(&mut g, 0x0001 | 0x0002 | 0x0080 | flags);
    be16(&mut g, glyph);
    bei16(&mut g, dx);
    bei16(&mut g, dy);
    for v in m {
        bei16(&mut g, (v * 16384.0).round() as i16);
    }
    g
}

#[test]
fn component_offsets_follow_the_scaled_and_unscaled_flags() {
    // OpenType 'glyf': SCALED_COMPONENT_OFFSET alone puts the offset in the
    // component's coordinate system, so the component's transform applies
    // to it too; the unscaled flag, neither flag, or both (invalid) add it
    // as it is. A rotation is where rules that only scale the offset by
    // some factor go wrong.
    /// Flags, matrix, offset, and where the square's corner (0, 0) lands.
    type Case = (u16, [f32; 4], (i16, i16), (f32, f32));
    const SCALED: u16 = 0x0800;
    const UNSCALED: u16 = 0x1000;
    let r = std::f32::consts::FRAC_1_SQRT_2;
    let turn = [r, r, -r, r]; // an eighth of a turn, anticlockwise
    let mirror = [-1.0, 0.0, 0.0, 0.5];
    let cases: [Case; 6] = [
        (SCALED, turn, (100, 0), (100.0 * r, 100.0 * r)),
        (SCALED, turn, (0, 100), (-100.0 * r, 100.0 * r)),
        (UNSCALED, turn, (100, 0), (100.0, 0.0)),
        (0, turn, (100, 0), (100.0, 0.0)),
        (SCALED | UNSCALED, turn, (100, 0), (100.0, 0.0)),
        (SCALED, mirror, (100, 40), (-100.0, 20.0)),
    ];
    let mut glyphs = vec![simple_glyph(&[SQUARE])];
    for &(flags, m, (dx, dy), _) in &cases {
        glyphs.push(transformed_component(0, flags, dx, dy, m));
    }
    let face = Face::parse(test_font_with(&glyphs)).unwrap();
    let mut outline = Outline::new();
    for (k, &(flags, m, _, (x, y))) in cases.iter().enumerate() {
        face.outline(GlyphId(k as u16 + 1), &mut outline).unwrap();
        let corner = outline.segments[0].start();
        assert!(
            (corner.x - x).abs() < 0.05 && (corner.y - y).abs() < 0.05,
            "flags {flags:#06x}, matrix {m:?}: corner at {corner:?}, expected ({x}, {y})"
        );
        // The square itself is transformed about that corner.
        let expected = (
            x + m[0] * 500.0 + m[2] * 700.0,
            y + m[1] * 500.0 + m[3] * 700.0,
        );
        assert!(
            outline.segments.iter().any(|s| {
                let p = s.end();
                (p.x - expected.0).abs() < 0.2 && (p.y - expected.1).abs() < 0.2
            }),
            "flags {flags:#06x}: no corner at {expected:?}"
        );
    }
}

#[test]
fn refuses_broken_files_by_name() {
    let good = test_font();
    assert_eq!(Face::parse(Vec::new()).unwrap_err(), FontError::Truncated);
    assert_eq!(
        Face::parse(b"not a font at all".to_vec()).unwrap_err(),
        FontError::BadMagic
    );
    assert_eq!(
        Face::parse_index(good.clone(), 1).unwrap_err(),
        FontError::FaceIndexOutOfRange
    );
    // Every prefix is refused or parsed, never panicked on; short ones are refused.
    for cut in 0..good.len() {
        let result = Face::parse(good[..cut].to_vec());
        if cut < 12 + 8 * 16 {
            assert!(result.is_err(), "prefix of {cut} bytes");
        }
    }
    // A table that points past the end of the file.
    let mut bad = good.clone();
    let glyf_record = 12 + 16;
    bad[glyf_record + 8..glyf_record + 12].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    assert_eq!(
        Face::parse(bad).unwrap_err(),
        FontError::BadOffset { table: *b"glyf" }
    );
    // A required table renamed away.
    let mut bad = good.clone();
    bad[12 + 2 * 16..12 + 2 * 16 + 4].copy_from_slice(b"hEAD");
    assert_eq!(
        Face::parse(bad).unwrap_err(),
        FontError::MissingTable { table: *b"head" }
    );
    // Zero units per em.
    let mut bad = good.clone();
    let head =
        u32::from_be_bytes(good[12 + 2 * 16 + 8..12 + 2 * 16 + 12].try_into().unwrap()) as usize;
    bad[head + 18..head + 20].copy_from_slice(&[0, 0]);
    assert_eq!(
        Face::parse(bad).unwrap_err(),
        FontError::BadTable { table: *b"head" }
    );
    // A glyph that promises more points than it holds, and a composite that
    // contains itself: named refusals, and the outline is left empty.
    let mut lying = simple_glyph(&[SQUARE]);
    lying[10..12].copy_from_slice(&900u16.to_be_bytes());
    let face = Face::parse(test_font_with(&[
        lying,
        composite_glyph(&[(1, 0, 0, 1.0), (1, 5, 5, 1.0)]),
    ]))
    .unwrap();
    let mut outline = Outline::new();
    assert_eq!(
        face.outline(GlyphId(0), &mut outline).unwrap_err(),
        FontError::BadGlyph
    );
    assert_eq!(
        face.outline(GlyphId(1), &mut outline).unwrap_err(),
        FontError::TooComplex
    );
    assert!(outline.is_empty());
}

fn rect(outline: &mut Outline, x0: f32, y0: f32, x1: f32, y1: f32, clockwise: bool) {
    let corners = [
        Point::new(x0, y0),
        Point::new(x0, y1),
        Point::new(x1, y1),
        Point::new(x1, y0),
    ];
    outline.move_to(corners[0]);
    for k in 1..4 {
        outline.line_to(corners[if clockwise { k } else { 4 - k }]);
    }
    outline.close();
}

fn total(bitmap: &GlyphBitmap) -> f32 {
    bitmap.data.iter().map(|&v| f32::from(v)).sum::<f32>() / 255.0
}

#[test]
fn coverage_is_the_covered_area_of_each_pixel() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let mut outline = Outline::new();
    rect(&mut outline, 0.0, 0.0, 5.0, 7.0, true);
    raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
    assert_eq!(
        (bitmap.width, bitmap.height, bitmap.left, bitmap.top),
        (5, 7, 0, 7)
    );
    assert!(bitmap.data.iter().all(|&v| v == 255));
    // Half a pixel to the right: same area, half-covered edge columns.
    raster.rasterize(&outline, 1.0, 0.5, 0.0, &mut bitmap);
    assert_eq!(bitmap.width, 6);
    assert!((total(&bitmap) - 35.0).abs() < 0.1);
    assert!(
        (i32::from(bitmap.data[0]) - 128).abs() <= 1
            && (i32::from(bitmap.data[5]) - 128).abs() <= 1
    );
    // The other winding direction gives the same picture.
    let forward = bitmap.data.clone();
    outline.clear();
    rect(&mut outline, 0.0, 0.0, 5.0, 7.0, false);
    raster.rasterize(&outline, 1.0, 0.5, 0.0, &mut bitmap);
    assert_eq!(bitmap.data, forward);
    // Two overlapping shapes cover their union once, not twice.
    outline.clear();
    rect(&mut outline, 0.0, 0.0, 6.0, 6.0, true);
    rect(&mut outline, 3.0, 3.0, 9.0, 9.0, true);
    raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
    assert!((total(&bitmap) - 63.0).abs() < 0.1, "{}", total(&bitmap));
    // A triangle: half the box, with partial pixels along the diagonal.
    outline.clear();
    outline.move_to(Point::new(0.0, 0.0));
    outline.line_to(Point::new(0.0, 8.0));
    outline.line_to(Point::new(8.0, 0.0));
    outline.close();
    raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
    assert!((total(&bitmap) - 32.0).abs() < 0.1, "{}", total(&bitmap));
}

#[test]
fn distance_field_measures_to_the_real_boundary() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let mut outline = Outline::new();
    rect(&mut outline, 0.0, 0.0, 10.0, 10.0, true);
    raster.distance_field(&outline, 1.0, 4.0, &mut bitmap);
    assert_eq!(
        (bitmap.width, bitmap.height, bitmap.left, bitmap.top),
        (18, 18, -4, 14)
    );
    let at = |b: &GlyphBitmap, x: u32, y: u32| i32::from(b.data[(y * b.width + x) as usize]);
    // Texel centres half a pixel inside and outside the left edge, mid-height.
    assert!(
        (at(&bitmap, 4, 9) - 143).abs() <= 1,
        "{}",
        at(&bitmap, 4, 9)
    );
    assert!(
        (at(&bitmap, 3, 9) - 112).abs() <= 1,
        "{}",
        at(&bitmap, 3, 9)
    );
    assert_eq!(at(&bitmap, 9, 9), 255);
    assert_eq!(at(&bitmap, 0, 0), 0);
    // A second square overlapping the first: the buried edges at x = 6 and
    // y = 6 must not show up as a seam inside the union.
    rect(&mut outline, 6.0, 0.0, 16.0, 10.0, true);
    raster.distance_field(&outline, 1.0, 4.0, &mut bitmap);
    assert_eq!(bitmap.width, 24);
    for x in 8..16 {
        assert_eq!(at(&bitmap, x, 9), 255, "seam at column {x}");
    }
}

#[test]
fn multi_channel_field_keeps_corners_and_agrees_with_the_plain_one() {
    let mut raster = Rasterizer::new();
    let (mut plain, mut multi) = (GlyphBitmap::new(), GlyphBitmap::new());
    let mut outline = Outline::new();
    rect(&mut outline, 0.0, 0.0, 10.0, 10.0, true);
    let median = |b: &GlyphBitmap, x: u32, y: u32| {
        let i = ((y * b.width + x) * 3) as usize;
        let (r, g, bl) = (b.data[i], b.data[i + 1], b.data[i + 2]);
        i32::from(r.min(g).max(r.max(g).min(bl)))
    };
    for clockwise in [true, false] {
        outline.clear();
        rect(&mut outline, 0.0, 0.0, 10.0, 10.0, clockwise);
        raster.distance_field(&outline, 1.0, 4.0, &mut plain);
        raster.multi_channel_distance_field(&outline, 1.0, 4.0, &mut multi);
        assert_eq!(
            (multi.width, multi.height, multi.left, multi.top),
            (18, 18, -4, 14)
        );
        assert_eq!(multi.data.len(), 18 * 18 * 3);
        // Beside an edge the two fields say the same thing.
        assert!((median(&multi, 4, 9) - 143).abs() <= 1 && (median(&multi, 3, 9) - 112).abs() <= 1);
        // Half a texel diagonally outside a corner the plain field measures
        // to the corner point (0.71 away); the median measures to the edges'
        // straight continuations (0.5 away), which is what keeps the corner
        // square when the field is magnified.
        let p = i32::from(plain.data[(3 * plain.width + 3) as usize]);
        assert!((p - 105).abs() <= 1, "plain {p}");
        assert!(
            (median(&multi, 3, 3) - 112).abs() <= 1,
            "median {}",
            median(&multi, 3, 3)
        );
        for y in 0..18 {
            for x in 0..18 {
                let p = plain.data[(y * 18 + x) as usize];
                assert_eq!(median(&multi, x, y) > 127, p > 127, "side at {x},{y}");
            }
        }
    }
    // Overlapping shapes: the buried edges leave no seam in any channel.
    outline.clear();
    rect(&mut outline, 0.0, 0.0, 10.0, 10.0, true);
    rect(&mut outline, 6.0, 0.0, 16.0, 10.0, true);
    raster.multi_channel_distance_field(&outline, 1.0, 4.0, &mut multi);
    for x in 8..16 {
        assert_eq!(median(&multi, x, 9), 255, "seam at column {x}");
    }
    // Through the atlas: three bytes per texel, same geometry as one channel.
    let (fonts, face) = library();
    let mut atlas = GlyphAtlas::new(AtlasConfig::msdf(128, 128, 40.0, 4.0));
    assert!(matches!(atlas.mode(), AtlasMode::Sdf { .. }));
    assert_eq!((atlas.channels(), atlas.pixels().len()), (3, 128 * 128 * 3));
    let key = GlyphKey {
        face,
        glyph: GlyphId(2),
        size: 10.0,
        subpixel_x: 0.0,
    };
    let g = atlas.glyph(&fonts, key).unwrap();
    assert_eq!(
        (g.rect.width, g.rect.height, g.distance_range),
        (28, 36, 2.0)
    );
    let centre = ((g.rect.y + 18) * 128 + g.rect.x + 14) as usize * 3;
    assert_eq!(atlas.pixels()[centre..centre + 3], [255, 255, 255]);
    let [u, v] = atlas.white_uv();
    let white = ((v * 128.0) as usize * 128 + (u * 128.0) as usize) * 3;
    assert_eq!(atlas.pixels()[white..white + 3], [255, 255, 255]);
}

#[test]
fn atlas_packs_evicts_and_reports_dirty_texels() {
    let (fonts, face) = library();
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(64, 64));
    assert_eq!(
        atlas.dirty_bounds(),
        Some(AtlasRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64
        })
    );
    atlas.clear_dirty();
    let [u, v] = atlas.white_uv();
    assert_eq!(
        atlas.pixels()[(v * 64.0) as usize * 64 + (u * 64.0) as usize],
        255
    );

    let key = |size: f32| GlyphKey {
        face,
        glyph: GlyphId(2),
        size,
        subpixel_x: 0.0,
    };
    let first = atlas.glyph(&fonts, key(20.0)).unwrap();
    assert_eq!((first.rect.width, first.rect.height), (10, 14));
    assert_eq!((first.left, first.top), (0.0, 14.0));
    let dirty = atlas.dirty_bounds().unwrap();
    assert!(dirty.x <= first.rect.x && dirty.x + dirty.width >= first.rect.x + first.rect.width);
    let texel = |a: &GlyphAtlas, r: AtlasRect| {
        a.pixels()[((r.y + r.height / 2) * a.width() + r.x + r.width / 2) as usize]
    };
    assert_eq!(texel(&atlas, first.rect), 255);
    atlas.clear_dirty();
    assert_eq!(
        atlas.glyph(&fonts, key(20.0)),
        Some(first),
        "cached: same place"
    );
    assert_eq!(atlas.dirty_rects(), []);
    assert_eq!(
        atlas.glyph(
            &fonts,
            GlyphKey {
                glyph: GlyphId(1),
                ..key(20.0)
            }
        ),
        None,
        "a space has no pixels"
    );

    // Far more glyph images than 64 x 64 holds: old ones make room, and the
    // ones asked for in the current frame never overlap each other.
    let generation = atlas.generation();
    for frame in 0..40 {
        atlas.begin_frame();
        let mut live: Vec<AtlasRect> = Vec::new();
        for k in 0..4 {
            let size = 12.0 + ((frame * 4 + k) % 60) as f32 * 0.5;
            let Some(g) = atlas.glyph(&fonts, key(size)) else {
                continue;
            };
            assert_eq!(texel(&atlas, g.rect), 255);
            for other in &live {
                let apart = g.rect.x + g.rect.width <= other.x
                    || other.x + other.width <= g.rect.x
                    || g.rect.y + g.rect.height <= other.y
                    || other.y + other.height <= g.rect.y;
                assert!(apart, "{:?} overlaps {other:?}", g.rect);
            }
            live.push(g.rect);
        }
        assert!(!live.is_empty(), "frame {frame} placed nothing");
    }
    assert_ne!(atlas.generation(), generation, "eviction is announced");
    assert_eq!(atlas.height(), 64, "a fixed-size atlas stays that size");
    assert!(atlas.glyph_count() < 60);

    // A growing atlas resizes instead and says so.
    let mut growing = GlyphAtlas::new(AtlasConfig {
        max_height: 256,
        ..AtlasConfig::coverage(64, 64)
    });
    for k in 0..24 {
        growing.glyph(&fonts, key(12.0 + k as f32)).unwrap();
    }
    assert!(growing.height() > 64 && growing.size_generation() > 0);
}

fn options(max_width: f32) -> LayoutOptions {
    LayoutOptions {
        max_width,
        snap_to_pixels: false,
        ..LayoutOptions::default()
    }
}

fn line_texts<'a>(layout: &TextLayout, text: &'a str) -> Vec<&'a str> {
    layout
        .lines()
        .iter()
        .map(|l| &text[l.bytes.start as usize..l.bytes.end as usize])
        .collect()
}

#[test]
fn wraps_aligns_and_measures() {
    // At 10 px every letter advances 6 px and a space 3 px.
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "aaa aaa aaa";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    assert_eq!(layout.lines().len(), 1);
    assert_eq!((layout.width(), layout.height()), (60.0, 10.0));
    assert_eq!(layout.lines()[0].baseline, 8.0);
    assert_eq!(
        measure(&fonts, text, &style, &options(f32::INFINITY)),
        [60.0, 10.0]
    );

    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(line_texts(&layout, text), ["aaa aaa ", "aaa"]);
    assert_eq!(layout.lines()[0].width, 39.0, "the trailing space hangs");
    assert_eq!(layout.height(), 20.0);
    for (align, x0, x1) in [
        (Align::Left, 0.0, 0.0),
        (Align::Center, 0.5, 11.0),
        (Align::Right, 1.0, 22.0),
    ] {
        layout.layout(
            &fonts,
            text,
            &style,
            &LayoutOptions {
                align,
                ..options(40.0)
            },
        );
        assert_eq!(
            (layout.lines()[0].x, layout.lines()[1].x),
            (x0, x1),
            "{align:?}"
        );
    }
    layout.layout(
        &fonts,
        text,
        &style,
        &LayoutOptions {
            align: Align::Justify,
            ..options(40.0)
        },
    );
    let last = layout.glyphs()[6];
    assert_eq!(
        last.x + last.advance,
        40.0,
        "a wrapped line is stretched to the full width"
    );
    assert_eq!(layout.lines()[1].width, 18.0, "the last line is not");

    // Break rules: after a hyphen, never at a no-break space, anywhere in a
    // word that is longer than the line, anywhere between CJK characters.
    let text = "aaaa-aaaa";
    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(line_texts(&layout, text), ["aaaa-", "aaaa"]);
    let text = "aaaa a\u{00A0}aaa";
    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(line_texts(&layout, text), ["aaaa ", "a\u{00A0}aaa"]);
    let text = "aaaaaaaaaa";
    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(line_texts(&layout, text), ["aaaaaa", "aaaa"]);
    layout.layout(
        &fonts,
        text,
        &style,
        &LayoutOptions {
            wrap: Wrap::None,
            ..options(40.0)
        },
    );
    assert_eq!(layout.lines().len(), 1);
    let text = "\u{65E5}\u{672C}\u{8A9E}\u{3002}\u{65E5}\u{672C}";
    layout.layout(&fonts, text, &style, &options(20.0));
    // Three fit on a line, but the full stop may not start one, so the
    // first line gives up its third character.
    assert_eq!(
        line_texts(&layout, text),
        ["\u{65E5}\u{672C}", "\u{8A9E}\u{3002}\u{65E5}", "\u{672C}"]
    );

    // A soft hyphen is invisible until a line breaks at it; then it shows.
    let text = "aaaa\u{00AD}aaaa";
    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(line_texts(&layout, text), ["aaaa\u{00AD}", "aaaa"]);
    assert_eq!(layout.lines()[0].width, 30.0);
    assert_eq!(layout.glyphs()[4].kind, GlyphKind::Glyph);
    assert_eq!(layout.glyphs()[4].glyph, GlyphId(5));
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    assert_eq!(
        (layout.width(), layout.glyphs()[4].kind),
        (48.0, GlyphKind::ZeroWidth)
    );
    // No room for the hyphen itself: the word is split where it runs out.
    let text = "aaaaaa\u{00AD}aaaa";
    layout.layout(&fonts, text, &style, &options(40.0));
    assert_eq!(layout.lines()[0].width, 36.0);
    assert_eq!(layout.glyphs()[6].kind, GlyphKind::ZeroWidth);

    // Kerning (A then B is -100 units = -1 px), tabs, spacing, line feeds.
    layout.layout(&fonts, "AB", &style, &options(f32::INFINITY));
    assert_eq!(layout.glyphs()[1].x, 5.0);
    layout.layout(
        &fonts,
        "AB",
        &style,
        &LayoutOptions {
            kerning: false,
            ..options(f32::INFINITY)
        },
    );
    assert_eq!(layout.glyphs()[1].x, 6.0);
    layout.layout(&fonts, "a\ta", &style, &options(f32::INFINITY));
    assert_eq!(
        layout.glyphs()[2].x,
        12.0,
        "tab stops every 4 spaces = 12 px"
    );
    layout.layout(
        &fonts,
        "aa a",
        &style.letter_spacing(1.0).word_spacing(2.0),
        &options(f32::INFINITY),
    );
    assert_eq!(layout.glyphs()[3].x, 7.0 + 7.0 + 6.0);
    layout.layout(
        &fonts,
        "a\r\n\na\n",
        &style,
        &LayoutOptions {
            line_spacing: 1.5,
            ..options(f32::INFINITY)
        },
    );
    assert_eq!(layout.lines().len(), 4, "the text ends with an empty line");
    assert_eq!(layout.height(), 60.0);
    assert!(layout.lines()[0].hard_break && !layout.lines()[3].hard_break);
    layout.layout(&fonts, "", &style, &options(f32::INFINITY));
    assert_eq!((layout.lines().len(), layout.height()), (1, 10.0));

    // Vertical alignment inside a box.
    let boxed = LayoutOptions {
        max_height: 50.0,
        vertical_align: VerticalAlign::Bottom,
        ..options(40.0)
    };
    layout.layout(&fonts, "aaa aaa aaa", &style, &boxed);
    assert_eq!(layout.lines()[0].top, 30.0);
}

#[test]
fn truncates_with_an_ellipsis() {
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    // The face has no ellipsis character, so three full stops... which it
    // also lacks: three missing-glyph boxes of 6 px each.
    let text = "aaa aaa aaa aaa aaa";
    let clamp = LayoutOptions {
        max_lines: 2,
        overflow: Overflow::Ellipsis,
        ..options(40.0)
    };
    layout.layout(&fonts, text, &style, &clamp);
    assert!(layout.truncated());
    assert_eq!(layout.lines().len(), 2);
    assert_eq!(layout.lines()[1].width, 36.0, "one word and the ellipsis");
    let ellipsis = layout
        .glyphs()
        .iter()
        .filter(|g| g.kind == GlyphKind::Ellipsis)
        .count();
    assert_eq!(ellipsis, 3);
    assert_eq!(
        layout.lines()[1].bytes.end as usize,
        text.len(),
        "the cut text belongs to the last line"
    );
    assert_eq!(layout.caret(text.len()).line, 1);

    let label = LayoutOptions {
        wrap: Wrap::None,
        overflow: Overflow::Ellipsis,
        ..options(60.0)
    };
    layout.layout(&fonts, text, &style, &label);
    assert!(layout.truncated() && layout.lines().len() == 1 && layout.width() <= 60.0);
    layout.layout(&fonts, "aaa", &style, &label);
    assert!(!layout.truncated());
    // Lines that do not fit the box's height are dropped the same way.
    let boxed = LayoutOptions {
        max_height: 25.0,
        overflow: Overflow::Clip,
        ..options(40.0)
    };
    layout.layout(&fonts, text, &style, &boxed);
    assert_eq!(layout.lines().len(), 2);
    assert!(layout.truncated());
    layout.layout(
        &fonts,
        text,
        &style,
        &LayoutOptions {
            overflow: Overflow::Visible,
            ..boxed
        },
    );
    assert_eq!(layout.lines().len(), 3);
}

#[test]
fn rich_runs_decorations_and_quads() {
    let (fonts, face) = library();
    let red = [1.0, 0.0, 0.0, 1.0];
    let runs = [
        TextRun {
            text: "aa ",
            style: TextStyle::new(face, 10.0),
        },
        TextRun {
            text: "aa",
            style: TextStyle::new(face, 20.0)
                .color(red)
                .underline(true)
                .strikethrough(true),
        },
    ];
    let mut layout = TextLayout::new();
    layout.layout_runs(&fonts, &runs, &options(f32::INFINITY));
    let line = &layout.lines()[0];
    assert_eq!(
        (line.ascent, line.descent, line.height),
        (16.0, 4.0, 20.0),
        "the tallest run sets the line"
    );
    assert_eq!(layout.glyphs()[0].y, layout.glyphs()[3].y, "one baseline");
    assert_eq!(
        (
            layout.glyphs()[3].run,
            layout.glyphs()[3].color,
            layout.glyphs()[3].byte_start
        ),
        (1, red, 3)
    );
    assert_eq!(layout.decorations().len(), 2);
    let bar = layout.decorations()[0];
    assert_eq!((bar.x, bar.width, bar.color), (15.0, 24.0, red));
    assert!(
        bar.y > line.baseline,
        "an underline sits below the baseline"
    );
    assert!(layout.decorations()[1].y < line.baseline);

    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(128, 128));
    let mut quads = Vec::new();
    layout.build_quads(&fonts, &mut atlas, 100.0, 50.0, &mut quads);
    assert_eq!(
        quads.len(),
        4 + 2,
        "four letters and two bars; the space draws nothing"
    );
    let q = quads[0];
    assert_eq!((q.x0, q.x1, q.y1), (100.0, 105.0, 50.0 + line.baseline));
    assert!(q.u1 > q.u0 && q.v1 > q.v0 && q.u1 <= 1.0 && q.v1 <= 1.0);
    assert_eq!(
        (quads[4].u0, quads[4].v0),
        (atlas.white_uv()[0], atlas.white_uv()[1])
    );

    // The same layout through a distance-field atlas: quads grow by the
    // spread, scaled to the drawn size.
    let mut sdf = GlyphAtlas::new(AtlasConfig::sdf(256, 256, 40.0, 4.0));
    quads.clear();
    layout.build_quads(&fonts, &mut sdf, 0.0, 0.0, &mut quads);
    assert_eq!(
        quads[0].distance_range, 2.0,
        "8 texels of range at a quarter of the stored size"
    );
    assert_eq!((quads[0].x0, quads[0].x1), (-1.0, 6.0));
    // A fallback face supplies what the first one lacks.
    let mut fonts = fonts;
    let other = fonts.load(test_font()).unwrap();
    assert_eq!(fonts.resolve(other, '!'), (other, GlyphId(0)));
    fonts.set_fallbacks(other, &[face]);
    assert_eq!(fonts.resolve(other, 'A'), (other, GlyphId(2)));
}

#[test]
fn reveals_a_range_and_fits_a_box() {
    let (fonts, face) = library();
    let mut layout = TextLayout::new();
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(128, 128));
    let mut quads = Vec::new();
    let style = TextStyle::new(face, 10.0).underline(true);
    layout.layout(&fonts, "aaaa aaaa", &style, &options(30.0));
    layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
    assert_eq!(quads.len(), 8 + 2, "eight letters, an underline per line");
    // The first six bytes: four letters and their bar, one letter and a
    // bar as long as that letter.
    quads.clear();
    layout.build_quads_range(&fonts, &mut atlas, 0.0, 0.0, 0..6, &mut quads);
    assert_eq!(quads.len(), 5 + 2);
    assert_eq!((quads[5].x0, quads[5].x1), (0.0, 24.0));
    assert_eq!((quads[6].x0, quads[6].x1), (0.0, 6.0));
    quads.clear();
    layout.build_quads_range(&fonts, &mut atlas, 0.0, 0.0, 0..0, &mut quads);
    assert_eq!(quads.len(), 0);

    // "aaaa aaaa" in a 60 x 24 box: at 20 px a word is 48 wide and two lines
    // are 40 tall; the box allows two lines of 12 px, where a word is 28.8.
    let boxed = LayoutOptions {
        max_height: 24.0,
        ..options(60.0)
    };
    let size = layout.layout_fit(
        &fonts,
        "aaaa aaaa",
        &TextStyle::new(face, 20.0),
        &boxed,
        4.0,
    );
    assert!(size > 11.5 && size <= 12.0, "{size}");
    assert!(layout.height() <= 24.0 && layout.width() <= 60.0 && layout.lines().len() == 2);
    // Room to spare: the asked-for size is kept.
    let roomy = LayoutOptions {
        max_height: 100.0,
        ..options(200.0)
    };
    assert_eq!(
        layout.layout_fit(
            &fonts,
            "aaaa aaaa",
            &TextStyle::new(face, 20.0),
            &roomy,
            4.0
        ),
        20.0
    );
    // A word is never split to make a size fit: it shrinks until it fits whole.
    let narrow = options(30.0);
    let size = layout.layout_fit(
        &fonts,
        "aaaaaaaaaa",
        &TextStyle::new(face, 20.0),
        &narrow,
        2.0,
    );
    assert!(
        size <= 5.0 && size > 4.8 && layout.lines().len() == 1,
        "{size}"
    );
}

#[test]
fn carets_hit_testing_and_selection() {
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "aaa aaa\naa";
    layout.layout(&fonts, text, &style, &options(30.0));
    assert_eq!(line_texts(&layout, text), ["aaa ", "aaa\n", "aa"]);
    assert_eq!(
        layout.caret(0),
        Caret {
            x: 0.0,
            top: 0.0,
            height: 10.0,
            line: 0
        }
    );
    assert_eq!(layout.caret(2).x, 12.0);
    assert_eq!(
        (layout.caret(4).x, layout.caret(4).line),
        (0.0, 1),
        "a wrap point belongs to the next line"
    );
    assert_eq!(
        (layout.caret(7).x, layout.caret(7).line),
        (18.0, 1),
        "before the line feed"
    );
    assert_eq!((layout.caret(8).x, layout.caret(8).line), (0.0, 2));
    assert_eq!((layout.caret(99).x, layout.caret(99).line), (12.0, 2));

    assert_eq!(layout.hit_test(-5.0, 5.0).index, 0);
    assert_eq!(layout.hit_test(8.0, 5.0).index, 1, "nearer the first gap");
    assert_eq!(layout.hit_test(10.0, 5.0).index, 2);
    assert_eq!(
        layout.hit_test(500.0, 5.0),
        3.into(),
        "end of a wrapped line: before the hanging space"
    );
    assert_eq!(
        layout.hit_test(500.0, 15.0),
        7.into(),
        "end of a line: before its line feed"
    );
    assert_eq!(layout.hit_test(500.0, 999.0).index, 10);
    assert_eq!(layout.hit_test(0.0, -50.0).index, 0);

    assert_eq!(
        (layout.line_start(5).index, layout.line_end(5).index),
        (4, 7)
    );
    assert_eq!(layout.caret_down(1, None).index, 5);
    assert_eq!(layout.caret_down(5, None).index, 9);
    assert_eq!(
        layout.caret_down(9, None),
        10.into(),
        "down on the last line goes to the end"
    );
    assert_eq!(layout.caret_up(9, None).index, 5);
    assert_eq!(
        layout.caret_up(2, None),
        0.into(),
        "up on the first line goes to the start"
    );
    assert_eq!(layout.caret_down(6, Some(0.0)), 8.into());

    let mut rects = Vec::new();
    layout.selection_rects(2..9, &mut rects);
    assert_eq!(rects.len(), 3);
    assert_eq!(
        (rects[0].x, rects[0].width, rects[0].y, rects[0].height),
        (12.0, 9.0, 0.0, 10.0)
    );
    assert_eq!((rects[2].x, rects[2].width, rects[2].y), (0.0, 6.0, 20.0));
    rects.clear();
    layout.selection_rects(3..3, &mut rects);
    assert_eq!(rects.len(), 0);
}

#[test]
fn cursor_moves_by_character_and_word() {
    let text = "héllo, wörld  foo_bar\r\nx";
    assert_eq!(next_char(text, 0), 1);
    assert_eq!(next_char(text, 1), 3, "past a two-byte character");
    assert_eq!(next_char(text, 2), 3, "from inside a character");
    assert_eq!(prev_char(text, 3), 1);
    assert_eq!(prev_char(text, 0), 0);
    assert_eq!(next_char(text, text.len()), text.len());
    let crlf = text.find('\r').unwrap();
    assert_eq!(next_char(text, crlf), crlf + 2, "CR LF is one step");
    assert_eq!(prev_char(text, crlf + 2), crlf);
    let combining = "e\u{0301}x";
    assert_eq!(
        next_char(combining, 0),
        3,
        "a letter and its accent are one step"
    );
    assert_eq!(prev_char(combining, 3), 0);

    assert_eq!(next_word(text, 0), 6, "to the punctuation after the word");
    assert_eq!(next_word(text, 6), 8, "past the comma and the space");
    assert_eq!(next_word(text, 8), 16);
    assert_eq!(prev_word(text, 16), 8);
    assert_eq!(prev_word(text, 8), 6);
    assert_eq!(prev_word(text, 3), 0);
    assert_eq!(next_word(text, 16), crlf + 2, "foo_bar is one word");
    assert_eq!(next_word(text, text.len()), text.len());
    assert_eq!(word_range(text, 10), 8..14);
    assert_eq!(word_range(text, 14), 14..16, "a run of spaces");
    assert_eq!(word_range(text, text.len()), text.len() - 1..text.len());
    assert_eq!(word_range("", 0), 0..0);
}

/// Rebuilds a font file with other tables: drops `drop`, adds `add`.
fn retable(font: &[u8], magic: u32, drop: &[&[u8; 4]], add: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    for i in 0..count {
        let rec = &font[12 + i * 16..28 + i * 16];
        let tag: [u8; 4] = rec[..4].try_into().unwrap();
        let offset = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let length = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !drop.contains(&&tag) {
            tables.push((tag, font[offset..offset + length].to_vec()));
        }
    }
    tables.extend(add.iter().map(|(tag, data)| (**tag, data.clone())));
    tables.sort_by_key(|t| t.0);
    let mut file = Vec::new();
    be32(&mut file, magic);
    be16(&mut file, tables.len() as u16);
    for _ in 0..3 {
        be16(&mut file, 0);
    }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        file.extend_from_slice(tag);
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

/// A CFF INDEX with one-byte or two-byte offsets.
fn cff_index(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    be16(&mut out, items.len() as u16);
    if items.is_empty() {
        return out;
    }
    out.push(2);
    let mut offset = 1u16;
    be16(&mut out, offset);
    for item in items {
        offset += item.len() as u16;
        be16(&mut out, offset);
    }
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

/// A charstring from numbers and operator bytes.
#[derive(Clone, Copy)]
enum Cs {
    N(i16),
    Op(u8),
    Raw(u8),
}

fn charstring(code: &[Cs]) -> Vec<u8> {
    let mut out = Vec::new();
    for c in code {
        match *c {
            Cs::N(v) if (-107..=107).contains(&v) => out.push((v + 139) as u8),
            Cs::N(v) => {
                out.push(28);
                bei16(&mut out, v);
            }
            Cs::Op(op) | Cs::Raw(op) => out.push(op),
        }
    }
    out
}

/// The test font again with PostScript outlines: glyph 2 draws its square
/// through a local subroutine, glyph 3 has hints, a hint mask and curves,
/// glyph 4 draws through a global subroutine.
fn cff_font() -> Vec<u8> {
    use Cs::{N, Op, Raw};
    let (rmoveto, vlineto, rlineto, rrcurveto, hhcurveto) = (Op(21), Op(7), Op(5), Op(8), Op(27));
    let (callsubr, callgsubr, ret, endchar, hstemhm, hintmask) =
        (Op(10), Op(29), Op(11), Op(14), Op(18), Op(19));
    let glyphs = vec![
        charstring(&[
            N(600),
            N(0),
            N(0),
            rmoveto,
            N(700),
            N(500),
            N(-700),
            vlineto,
            endchar,
        ]),
        charstring(&[endchar]),
        charstring(&[N(0), N(0), rmoveto, N(-107), callsubr, endchar]),
        charstring(&[
            N(77),
            N(1),
            N(2),
            hstemhm,
            N(3),
            N(4),
            hintmask,
            Raw(0xC0),
            N(100),
            N(100),
            rmoveto,
            N(0),
            N(200),
            N(100),
            N(100),
            N(200),
            N(0),
            rrcurveto,
            N(0),
            N(-300),
            rlineto,
            N(-100),
            N(-50),
            N(-50),
            N(-100),
            hhcurveto,
            endchar,
        ]),
        charstring(&[N(50), N(50), rmoveto, N(-107), callgsubr, endchar]),
        charstring(&[N(300), Op(22), N(10), N(10), N(20), N(-5), rlineto, endchar]),
    ];
    let global = cff_index(&[charstring(&[
        N(100),
        N(0),
        N(0),
        N(100),
        N(-100),
        N(0),
        rlineto,
        ret,
    ])]);
    let local = cff_index(&[charstring(&[N(700), N(500), N(-700), vlineto, ret])]);
    cff_font_from(&glyphs, &global, &local)
}

/// A PostScript-outline version of the test font from its charstrings and
/// its global and local subroutine INDEXes.
fn cff_font_from(glyphs: &[Vec<u8>], global: &[u8], local: &[u8]) -> Vec<u8> {
    let (global, local) = (global.to_vec(), local.to_vec());
    let char_strings = cff_index(glyphs);
    let private_len = 6usize;

    let header = vec![1u8, 0, 4, 1];
    let names = cff_index(&[b"T".to_vec()]);
    let strings = cff_index(&[]);
    // The top DICT is 17 bytes whatever the numbers are, so its own INDEX
    // has a known size and the offsets can be worked out up front.
    let top_len = cff_index(&[vec![0; 17]]).len();
    let char_strings_at = header.len() + names.len() + top_len + strings.len() + global.len();
    let private_at = char_strings_at + char_strings.len();
    let mut top = vec![29];
    be32(&mut top, char_strings_at as u32);
    top.push(17);
    top.push(29);
    be32(&mut top, private_len as u32);
    top.push(29);
    be32(&mut top, private_at as u32);
    top.push(18);
    let mut private = vec![29];
    be32(&mut private, private_len as u32);
    private.push(19);

    let mut cff = header;
    cff.extend(names);
    cff.extend(cff_index(&[top]));
    cff.extend(strings);
    cff.extend(global);
    cff.extend(char_strings);
    cff.extend(private);
    cff.extend(local);
    retable(
        &test_font(),
        0x4F54_544F,
        &[b"glyf", b"loca"],
        &[(b"CFF ", cff)],
    )
}

#[test]
fn postscript_outlines_run_their_charstrings() {
    let bytes = cff_font();
    let face = Face::parse(bytes.clone()).unwrap();
    assert_eq!(face.glyph('A'), Some(GlyphId(2)));
    let mut outline = Outline::new();
    for glyph in [0, 2] {
        face.outline(GlyphId(glyph), &mut outline).unwrap();
        assert_eq!(outline.contour_ends, [4], "glyph {glyph}");
        let b = outline.bounds().unwrap();
        assert_eq!(
            (b.x_min, b.y_min, b.x_max, b.y_max),
            (0.0, 0.0, 500.0, 700.0),
            "glyph {glyph}"
        );
    }
    assert_eq!(face.glyph_bounds(GlyphId(2)), outline.bounds());
    face.outline(GlyphId(1), &mut outline).unwrap();
    assert!(outline.is_empty());
    // Width, stem hints and the hint mask are skipped; the curves land where
    // the operators say.
    face.outline(GlyphId(3), &mut outline).unwrap();
    let p = Point::new;
    assert_eq!(
        outline.segments,
        [
            Segment::Cubic(
                p(100.0, 100.0),
                p(100.0, 300.0),
                p(200.0, 400.0),
                p(400.0, 400.0)
            ),
            Segment::Line(p(400.0, 400.0), p(400.0, 100.0)),
            Segment::Cubic(
                p(400.0, 100.0),
                p(300.0, 100.0),
                p(250.0, 50.0),
                p(150.0, 50.0)
            ),
            Segment::Line(p(150.0, 50.0), p(100.0, 100.0)),
        ]
    );
    face.outline(GlyphId(4), &mut outline).unwrap();
    let b = outline.bounds().unwrap();
    assert_eq!(
        (b.x_min, b.y_min, b.x_max, b.y_max),
        (50.0, 50.0, 150.0, 150.0)
    );
    face.outline(GlyphId(5), &mut outline).unwrap();
    assert_eq!(
        outline.segments[0],
        Segment::Line(p(300.0, 0.0), p(310.0, 10.0))
    );

    // The same rasteriser and layout work on them.
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    face.outline(GlyphId(2), &mut outline).unwrap();
    raster.rasterize(&outline, face.scale(10.0), 0.0, 0.0, &mut bitmap);
    assert_eq!((bitmap.width, bitmap.height), (5, 7));
    assert!(bitmap.data.iter().all(|&v| v == 255));
    face.outline(GlyphId(3), &mut outline).unwrap();
    raster.rasterize(&outline, face.scale(100.0), 0.0, 0.0, &mut bitmap);
    assert!(
        total(&bitmap) > 400.0,
        "the curved glyph has area: {}",
        total(&bitmap)
    );

    // Cut anywhere, the file is refused or its glyphs are, without a panic.
    for cut in (0..bytes.len()).rev().take(400) {
        if let Ok(face) = Face::parse(bytes[..cut].to_vec()) {
            for glyph in 0..face.glyph_count() {
                let _ = face.outline(GlyphId(glyph), &mut outline);
            }
        }
    }
    // A subroutine that calls itself runs out of depth, by name.
    let mut looping = bytes.clone();
    let at = looping
        .windows(4)
        .rposition(|w| w == [28, 2, 188, 28])
        .unwrap_or(0);
    assert!(at > 0, "the local subroutine's bytes were not found");
    // -107 callsubr: subroutine 0 calling subroutine 0.
    looping[at..at + 2].copy_from_slice(&[32, 10]);
    let face = Face::parse(looping).unwrap();
    assert_eq!(
        face.outline(GlyphId(2), &mut outline).unwrap_err(),
        FontError::TooComplex
    );
}

/// The test font with its character map replaced by one subtable.
fn font_with_cmap(encoding: u16, subtable: &[u8]) -> Vec<u8> {
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, encoding] {
        be16(&mut cmap, v);
    }
    be32(&mut cmap, 12);
    cmap.extend_from_slice(subtable);
    retable(&test_font(), 0x0001_0000, &[b"cmap"], &[(b"cmap", cmap)])
}

#[test]
fn reads_every_supported_character_map_format() {
    // Format 0: one byte per character.
    let mut sub = Vec::new();
    for v in [0u16, 262, 0] {
        be16(&mut sub, v);
    }
    let mut bytes = [0u8; 256];
    bytes[usize::from(b'A')] = 2;
    bytes[0xE9] = 3;
    sub.extend_from_slice(&bytes);
    let face = Face::parse(font_with_cmap(1, &sub)).unwrap();
    assert_eq!(
        (face.glyph('A'), face.glyph('é'), face.glyph('B')),
        (Some(GlyphId(2)), Some(GlyphId(3)), None)
    );
    assert_eq!(face.glyph('\u{4E2D}'), None);

    // Format 6: a dense run starting at 'A'.
    let mut sub = Vec::new();
    for v in [6u16, 16, 0, 0x41, 3, 2, 3, 4] {
        be16(&mut sub, v);
    }
    let face = Face::parse(font_with_cmap(1, &sub)).unwrap();
    assert_eq!(
        (face.glyph('A'), face.glyph('C')),
        (Some(GlyphId(2)), Some(GlyphId(4)))
    );
    assert_eq!((face.glyph('@'), face.glyph('D')), (None, None));

    // Formats 12 and 13: 32-bit groups; 12 counts up from the first glyph,
    // 13 maps the whole group to one glyph.
    for format in [12u16, 13] {
        let mut sub = Vec::new();
        be16(&mut sub, format);
        be16(&mut sub, 0);
        for v in [
            16 + 3 * 12u32,
            0,
            3,
            0x41,
            0x43,
            2,
            0x1F600,
            0x1F601,
            4,
            0x2_0000,
            0x2_0010,
            60000,
        ] {
            be32(&mut sub, v);
        }
        let face = Face::parse(font_with_cmap(10, &sub)).unwrap();
        let expect = if format == 12 {
            [2, 4, 4, 5]
        } else {
            [2, 2, 4, 4]
        };
        let got = ['A', 'C', '\u{1F600}', '\u{1F601}'].map(|c| face.glyph(c).map(|g| g.0));
        assert_eq!(got, expect.map(Some), "format {format}");
        assert_eq!(face.glyph('D'), None);
        assert_eq!(
            face.glyph('\u{20000}'),
            None,
            "a glyph id past the face's count is no glyph"
        );
    }

    // A subtable in a format this crate does not read leaves the face
    // usable, with no characters.
    let face = Face::parse(font_with_cmap(1, &[0, 2, 0, 0])).unwrap();
    assert_eq!(face.glyph('A'), None);
    let mut layout = TextLayout::new();
    let mut fonts = FontLibrary::new();
    let id = fonts.add(face);
    layout.layout(
        &fonts,
        "AB",
        &TextStyle::new(id, 10.0),
        &LayoutOptions::default(),
    );
    assert_eq!(
        layout.glyphs()[0].glyph,
        GlyphId(0),
        "the missing-glyph box stands in"
    );
    assert_eq!(layout.width(), 12.0);
}

/// The PostScript-outline test font with glyph 1 replaced by `code`.
fn cff_font_of(code: &[Cs]) -> Vec<u8> {
    use Cs::{N, Op};
    let empty = charstring(&[Op(14)]);
    let mut glyphs = vec![empty.clone(); 6];
    glyphs[1] = charstring(code);
    let subr = cff_index(&[charstring(&[N(1), N(1), Op(5), Op(11)])]);
    cff_font_from(&glyphs, &subr, &subr)
}

#[test]
fn hostile_charstring_arithmetic_is_refused_by_name() {
    use Cs::{N, Op, Raw};
    let (dup, mul, sub) = ([Op(12), Raw(27)], [Op(12), Raw(24)], [Op(12), Raw(11)]);
    let mut outline = Outline::new();

    // Infinity and then not-a-number from the arithmetic operators, used as
    // a coordinate after hundreds of long edges: the glyph is refused when
    // it is decoded, so nothing downstream ever sees such a coordinate.
    let mut code = vec![N(0), N(0), Op(21)];
    for _ in 0..400 {
        code.extend([N(20000), N(20000), Op(5), N(-20000), N(-20000), Op(5)]);
    }
    code.push(N(32767));
    for _ in 0..4 {
        code.extend(dup);
        code.extend(mul);
    }
    code.extend(dup);
    code.extend(sub);
    code.extend([N(0), Op(5), Op(14)]);
    let face = Face::parse(cff_font_of(&code)).unwrap();
    assert_eq!(
        face.outline(GlyphId(1), &mut outline),
        Err(FontError::BadGlyph)
    );
    assert!(outline.is_empty());
    assert_eq!(face.glyph_bounds(GlyphId(1)), None);

    // A coordinate that is finite but absurd is refused the same way.
    let mut code = vec![N(0), N(0), Op(21), N(32767)];
    code.extend(dup);
    code.extend(mul);
    code.extend([N(0), Op(5), Op(14)]);
    let face = Face::parse(cff_font_of(&code)).unwrap();
    assert_eq!(
        face.outline(GlyphId(1), &mut outline),
        Err(FontError::BadGlyph)
    );

    // A subroutine number far outside any index (32767^4, then the bias
    // added to it): refused, with no integer overflow on the way.
    for call in [Op(29), Op(10)] {
        let mut code = vec![N(32767)];
        for _ in 0..2 {
            code.extend(dup);
            code.extend(mul);
        }
        code.extend([call, Op(14)]);
        let face = Face::parse(cff_font_of(&code)).unwrap();
        assert_eq!(
            face.outline(GlyphId(1), &mut outline),
            Err(FontError::BadGlyph)
        );
    }
    // And through layout and the atlas: nothing is drawn, nothing panics.
    let mut fonts = FontLibrary::new();
    let id = fonts.add(face);
    let mut atlas = GlyphAtlas::new(AtlasConfig::sdf(128, 128, 32.0, 4.0));
    let key = GlyphKey {
        face: id,
        glyph: GlyphId(1),
        size: 20.0,
        subpixel_x: 0.0,
    };
    assert_eq!(atlas.glyph(&fonts, key), None);
}

/// Every texel in the one-texel ring around a glyph's rectangle.
fn ring_is_empty(atlas: &GlyphAtlas, r: AtlasRect) -> bool {
    let (w, h, channels) = (atlas.width(), atlas.height(), atlas.channels() as usize);
    let (x0, y0) = (r.x.saturating_sub(1), r.y.saturating_sub(1));
    let (x1, y1) = ((r.x + r.width).min(w - 1), (r.y + r.height).min(h - 1));
    (y0..=y1).all(|y| {
        (x0..=x1).all(|x| {
            let inside = x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
            let at = (y * w + x) as usize * channels;
            inside || atlas.pixels()[at..at + channels].iter().all(|&v| v == 0)
        })
    })
}

#[test]
fn atlas_padding_stays_empty_through_eviction() {
    // Shelves are freed and laid out again with other heights; the rows
    // between glyphs must still be empty, or filtering bleeds old glyphs
    // into new ones.
    let (fonts, face) = library();
    for config in [
        AtlasConfig::coverage(128, 128),
        AtlasConfig::sdf(128, 128, 24.0, 3.0),
        AtlasConfig::msdf(128, 128, 24.0, 3.0),
    ] {
        let sdf = !matches!(config.mode, AtlasMode::Coverage);
        let mut atlas = GlyphAtlas::new(config);
        let mut seed = 7u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut placed = 0;
        for _ in 0..300 {
            atlas.begin_frame();
            for _ in 0..6 {
                // In a distance-field atlas the size plays no part in the
                // key, so the glyph id is what varies there.
                let glyph = GlyphId(if sdf {
                    (next() % 4 + 2) as u16
                } else {
                    2 + (next() % 2) as u16
                });
                let size = 10.0 + (next() % 60) as f32;
                let key = GlyphKey {
                    face,
                    glyph,
                    size,
                    subpixel_x: 0.0,
                };
                if let Some(g) = atlas.glyph(&fonts, key) {
                    placed += 1;
                    assert!(
                        ring_is_empty(&atlas, g.rect),
                        "stale texels beside {:?}",
                        g.rect
                    );
                }
            }
            if sdf && next() % 3 == 0 {
                // Force turnover in an atlas that would otherwise settle.
                atlas.clear();
            }
        }
        assert!(placed > 300);
    }
}

#[test]
fn evictions_upload_only_the_glyphs_placed_and_their_padding() {
    // Freed glyphs are left where they are, and a glyph's padding is
    // emptied when the glyph is placed: in every frame, each dirty
    // rectangle is a glyph placed in that frame with its padding, and the
    // rectangles still describe every change exactly.
    let (fonts, face) = library();
    for config in [
        AtlasConfig::coverage(128, 128),
        AtlasConfig::sdf(128, 128, 100.0, 4.0),
        AtlasConfig::msdf(128, 128, 100.0, 4.0),
    ] {
        let sdf = !matches!(config.mode, AtlasMode::Coverage);
        let mut atlas = GlyphAtlas::new(config);
        let (width, channels) = (atlas.width() as usize, atlas.channels() as usize);
        let mut shadow = atlas.pixels().to_vec();
        atlas.clear_dirty();
        let pad = config.padding;
        let generation = atlas.generation();
        let mut seed = 99u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for frame in 0..300 {
            atlas.begin_frame();
            let mut padded = Vec::new();
            for _ in 0..4 {
                let glyph = GlyphId(if sdf {
                    (next() % 4 + 2) as u16
                } else {
                    2 + (next() % 2) as u16
                });
                let key = GlyphKey {
                    face,
                    glyph,
                    size: 10.0 + (next() % 60) as f32,
                    subpixel_x: 0.0,
                };
                if let Some(g) = atlas.glyph(&fonts, key) {
                    let r = g.rect;
                    padded.push(AtlasRect {
                        x: r.x - pad,
                        y: r.y - pad,
                        width: r.width + 2 * pad,
                        height: r.height + 2 * pad,
                    });
                }
            }
            for d in atlas.dirty_rects() {
                assert!(
                    padded.contains(d),
                    "frame {frame}: {d:?} was uploaded but no glyph was placed there"
                );
                for y in d.y as usize..(d.y + d.height) as usize {
                    let row = (y * width + d.x as usize) * channels
                        ..(y * width + (d.x + d.width) as usize) * channels;
                    shadow[row.clone()].copy_from_slice(&atlas.pixels()[row]);
                }
            }
            assert!(
                shadow == atlas.pixels(),
                "frame {frame}: a change went unreported"
            );
            atlas.clear_dirty();
        }
        assert!(
            atlas.generation().wrapping_sub(generation) > 50,
            "{:?}: glyphs were evicted again and again",
            config.mode
        );
    }

    // More new glyphs in one frame than there are dirty rectangles: each
    // further one is merged into a neighbour, not everything into one
    // rectangle over the whole of it.
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(1024, 1024));
    atlas.clear_dirty();
    atlas.begin_frame();
    let area = |r: &AtlasRect| u64::from(r.width) * u64::from(r.height);
    let mut placed = Vec::new();
    for k in 0..200u16 {
        let key = GlyphKey {
            face,
            glyph: GlyphId(2 + k % 2),
            size: 8.0 + f32::from(k / 2) * 0.25,
            subpixel_x: 0.0,
        };
        let r = atlas.glyph(&fonts, key).unwrap().rect;
        placed.push(AtlasRect {
            x: r.x - 1,
            y: r.y - 1,
            width: r.width + 2,
            height: r.height + 2,
        });
    }
    let rects = atlas.dirty_rects();
    assert!(rects.len() <= 64);
    for p in &placed {
        assert!(
            rects.iter().any(|d| d.x <= p.x
                && d.y <= p.y
                && p.x + p.width <= d.x + d.width
                && p.y + p.height <= d.y + d.height),
            "{p:?} is not reported"
        );
    }
    let uploaded: u64 = rects.iter().map(area).sum();
    let needed: u64 = placed.iter().map(area).sum();
    let bounds = area(&atlas.dirty_bounds().unwrap());
    assert!(
        uploaded * 10 < needed * 13,
        "{uploaded} texels uploaded for {needed} placed (bounds {bounds})"
    );
}

#[test]
fn outlines_that_cannot_be_drawn_come_back_empty_and_quickly() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    // A thousand long edges and then one coordinate that is not a number,
    // or not finite: there is no pixel box, so nothing is attempted.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut outline = Outline::new();
        outline.move_to(Point::new(0.0, 0.0));
        for _ in 0..1000 {
            outline.line_to(Point::new(900.0, 900.0));
            outline.line_to(Point::new(0.0, 0.0));
        }
        outline.line_to(Point::new(bad, 10.0));
        outline.close();
        assert_eq!(outline.bounds(), None);
        raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
        assert!(bitmap.is_empty() && bitmap.data.is_empty());
        raster.distance_field(&outline, 1.0, 6.0, &mut bitmap);
        assert!(bitmap.is_empty() && bitmap.data.is_empty());
        raster.multi_channel_distance_field(&outline, 1.0, 6.0, &mut bitmap);
        assert!(bitmap.is_empty() && bitmap.data.is_empty());
    }
    // The same thousands of edges with honest coordinates: far more work
    // than any glyph needs, counted as it is done and refused.
    let mut outline = Outline::new();
    outline.move_to(Point::new(0.0, 0.0));
    for _ in 0..4000 {
        outline.line_to(Point::new(900.0, 900.0));
        outline.line_to(Point::new(0.0, 1.0));
    }
    outline.close();
    raster.distance_field(&outline, 1.0, 6.0, &mut bitmap);
    assert!(bitmap.is_empty(), "the plain field's budget");
    raster.multi_channel_distance_field(&outline, 1.0, 6.0, &mut bitmap);
    assert!(bitmap.is_empty(), "the multi-channel field's budget");
    for _ in 0..3 {
        // Coverage has a budget of its own, reached with more edge still.
        for _ in 0..4000 {
            outline.move_to(Point::new(0.0, 0.0));
            outline.line_to(Point::new(900.0, 900.0));
            outline.line_to(Point::new(0.0, 1.0));
        }
        outline.close();
    }
    raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
    assert!(bitmap.is_empty(), "the coverage budget");

    // Arguments that are not numbers, not finite, zero or negative.
    let mut square = Outline::new();
    rect(&mut square, 0.0, 0.0, 10.0, 10.0, true);
    for scale in [f32::NAN, f32::INFINITY, -1.0, 0.0, 1.0e30] {
        raster.rasterize(&square, scale, 0.0, 0.0, &mut bitmap);
        assert!(bitmap.is_empty(), "scale {scale}");
        raster.distance_field(&square, scale, 4.0, &mut bitmap);
        assert!(bitmap.is_empty(), "scale {scale}");
        raster.multi_channel_distance_field(&square, scale, 4.0, &mut bitmap);
        assert!(bitmap.is_empty(), "scale {scale}");
    }
    raster.rasterize(&square, 1.0, f32::NAN, f32::INFINITY, &mut bitmap);
    assert!(bitmap.is_empty());
    for spread in [f32::NAN, f32::INFINITY, -3.0, 0.0, 1.0e9] {
        raster.distance_field(&square, 1.0, spread, &mut bitmap);
        assert!(
            !bitmap.is_empty() && bitmap.width <= 10 + 2 * 64,
            "spread {spread}"
        );
        raster.multi_channel_distance_field(&square, 1.0, spread, &mut bitmap);
        assert_eq!(
            bitmap.data.len(),
            (bitmap.width * bitmap.height * 3) as usize
        );
    }
    // A real shape at a large size is nowhere near any budget.
    raster.rasterize(&square, 300.0, 0.0, 0.0, &mut bitmap);
    assert_eq!((bitmap.width, bitmap.height), (3000, 3000));
    assert!(bitmap.data.iter().all(|&v| v == 255));
    raster.distance_field(&square, 60.0, 16.0, &mut bitmap);
    assert_eq!(bitmap.width, 632);
    raster.release_memory();
    raster.rasterize(&square, 1.0, 0.0, 0.0, &mut bitmap);
    assert_eq!(total(&bitmap), 100.0);
}

#[test]
fn coverage_matches_the_area_of_slanted_shapes() {
    // Edges that cross many pixel columns in one row, many rows in one
    // column, and pixel corners exactly; either direction; any offset.
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let shapes: [&[(f32, f32)]; 4] = [
        &[(0.0, 0.0), (10.0, 3.0), (2.0, 9.0)],
        &[(0.3, 0.2), (17.9, 0.9), (16.1, 1.6), (0.7, 1.1)],
        &[(1.0, 0.0), (1.5, 20.0), (0.2, 13.0)],
        &[(0.0, 0.0), (4.0, 4.0), (8.0, 0.0), (4.0, 2.0)],
    ];
    for points in shapes {
        // The shoelace formula gives the exact area.
        let n = points.len();
        let doubled: f32 = (0..n)
            .map(|i| {
                let (a, b) = (points[i], points[(i + 1) % n]);
                a.0 * b.1 - b.0 * a.1
            })
            .sum();
        let area = doubled.abs() * 0.5;
        for reversed in [false, true] {
            for (scale, ox, oy) in [(1.0, 0.0, 0.0), (1.0, 0.37, 0.81), (3.3, 0.5, 0.25)] {
                let mut outline = Outline::new();
                let order: Vec<usize> = if reversed {
                    (0..n).rev().collect()
                } else {
                    (0..n).collect()
                };
                outline.move_to(Point::new(points[order[0]].0, points[order[0]].1));
                for &i in &order[1..] {
                    outline.line_to(Point::new(points[i].0, points[i].1));
                }
                outline.close();
                raster.rasterize(&outline, scale, ox, oy, &mut bitmap);
                let want = area * scale * scale;
                // Each pixel is rounded to 1/255: allow that much per pixel
                // the outline passes through.
                let slack = 0.004 * (bitmap.width + bitmap.height) as f32 * 2.0 + 0.01;
                assert!(
                    (total(&bitmap) - want).abs() <= slack,
                    "area {} against {want} (scale {scale}, offset {ox},{oy}, reversed {reversed})",
                    total(&bitmap)
                );
            }
        }
    }
    // Where two overlapping contours both cut one pixel their areas are
    // added and capped: the pixel is never lighter than the true union and
    // never more than fully covered.
    let mut outline = Outline::new();
    rect(&mut outline, 0.0, 0.0, 4.5, 10.0, true);
    rect(&mut outline, 0.0, 5.5, 10.0, 10.0, true);
    raster.rasterize(&outline, 1.0, 0.0, 0.0, &mut bitmap);
    let union = 4.5 * 10.0 + 10.0 * 4.5 - 4.5 * 4.5;
    assert!(
        total(&bitmap) >= union - 0.05 && total(&bitmap) <= union + 0.3,
        "{}",
        total(&bitmap)
    );
}

#[test]
fn distance_fields_have_no_seam_where_contours_barely_overlap_or_touch() {
    // A bar with a stem standing on it: the stem reaches well into the bar,
    // a third of a texel into it, or only touches it. In each case the two
    // texels at the junction are deep inside the ink.
    let mut raster = Rasterizer::new();
    let (mut plain, mut multi) = (GlyphBitmap::new(), GlyphBitmap::new());
    // What the multi-channel median reads there with a generous overlap; it
    // is lower than the plain distance next to an inside corner by design
    // (each channel measures to an edge's straight continuation), and must
    // not depend on how far the contours overlap.
    let mut reference = [0i32; 2];
    for reach in [1.0, 0.3, 0.0] {
        let mut outline = Outline::new();
        rect(&mut outline, 0.0, 10.0, 20.0, 14.0, true);
        rect(&mut outline, 8.0, 14.0 - reach, 12.0, 30.0, true);
        raster.distance_field(&outline, 1.0, 4.0, &mut plain);
        raster.multi_channel_distance_field(&outline, 1.0, 4.0, &mut multi);
        assert_eq!((plain.left, plain.top), (-4, 34));
        // Texel centres at x = 9.5, y = 14.5 (in the stem) and 13.5 (in the bar).
        for (k, row) in [19u32, 20].into_iter().enumerate() {
            let at = (row * plain.width + 13) as usize;
            let value = i32::from(plain.data[at]);
            assert!(
                (value - 176).abs() <= 3,
                "reach {reach}, row {row}: {value}"
            );
            let m = &multi.data[at * 3..at * 3 + 3];
            let median = i32::from(m[0].min(m[1]).max(m[0].max(m[1]).min(m[2])));
            if reach == 1.0 {
                reference[k] = median;
            }
            assert!(median > 150, "reach {reach}, row {row}: median {median}");
            assert!(
                (median - reference[k]).abs() <= 4,
                "reach {reach}, row {row}: median {median} against {}",
                reference[k]
            );
        }
    }
}

/// A PostScript-outline font whose glyph 2 (`A`) is about the most
/// expensive thing the distance fields' boundary filter can be handed from
/// a file: a sliver 20,800 units long, drawn first, then a saw of about
/// 50,000 short lines within 12 units of height, all in the sliver's pixel
/// row at 48 pixels per em. Every probe along the sliver's long edges scans
/// every line of that row, and the saw's teeth change the answer from one
/// probe to the next.
fn sliver_over_a_crowded_row_font() -> Vec<u8> {
    use Cs::{N, Op};
    let (rmoveto, rlineto, callsubr, ret, endchar) = (Op(21), Op(5), Op(10), Op(11), Op(14));
    let mut glyph = vec![N(0), N(3), rmoveto];
    glyph.extend([N(20_800), N(0), rlineto, N(0), N(6), rlineto]);
    glyph.extend([N(-20_800), N(0), rlineto, N(0), N(-3), rmoveto]);
    // Local subroutine 0 draws 11 teeth to the right, 1 a zigzag of 22
    // lines back to the left.
    for (subr, calls) in [(-107, 1818), (-106, 450)] {
        for _ in 0..calls {
            glyph.extend([N(subr), callsubr]);
        }
    }
    glyph.push(endchar);
    let lines = |pair: [i16; 4]| {
        let mut code = Vec::new();
        for _ in 0..11 {
            code.extend(pair.map(N));
        }
        code.extend([rlineto, ret]);
        charstring(&code)
    };
    let mut glyphs = vec![charstring(&[endchar]); 6];
    glyphs[2] = charstring(&glyph);
    let local = cff_index(&[lines([1, 12, 0, -12]), lines([-1, 6, -1, -6])]);
    cff_font_from(&glyphs, &cff_index(&[]), &local)
}

#[test]
#[allow(
    clippy::disallowed_methods,
    clippy::print_stdout,
    reason = "a test that times the rasteriser and reports the figures"
)]
fn a_long_line_over_a_crowded_row_cannot_stall_the_distance_fields() {
    // Before the budget was charged probe by probe, the caller's outline
    // below took 6.6 to 14.5 s in a release build and the font's glyph 0.4
    // to 0.75 s through a 1024 atlas; now each takes 40 to 90 ms on a busy
    // machine (0.25 to 0.55 s unoptimised). The ceilings leave room for a
    // machine running other work, and each case gets three tries: the
    // fastest must come in under the ceiling.
    let ceiling = if cfg!(debug_assertions) { 6.0 } else { 0.5 };
    let timed = |what: &str, run: &mut dyn FnMut()| {
        let mut best = f64::INFINITY;
        for _ in 0..3 {
            let start = std::time::Instant::now();
            run();
            best = best.min(start.elapsed().as_secs_f64());
            if best < ceiling {
                break;
            }
        }
        println!("{what}: {:.1} ms", best * 1e3);
        assert!(
            best < ceiling,
            "{what} took {best:.2} s at best (ceiling {ceiling} s)"
        );
    };

    // Straight from a caller: a 4,000-pixel sliver, then a closed zigzag of
    // 190,000 short lines inside the same pixel row.
    let mut outline = Outline::new();
    rect(&mut outline, 0.0, 0.3, 4000.0, 0.6, true);
    outline.move_to(Point::new(0.0, 0.1));
    for i in 1..190_000 {
        let x = i as f32 * (4000.0 / 190_000.0);
        outline.line_to(Point::new(x, if i % 2 == 1 { 0.9 } else { 0.1 }));
    }
    outline.close();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    timed("caller outline, plain field", &mut || {
        raster.distance_field(&outline, 1.0, 6.0, &mut bitmap);
    });
    timed("caller outline, multi-channel field", &mut || {
        raster.multi_channel_distance_field(&outline, 1.0, 6.0, &mut bitmap);
    });

    // The same idea from a font file, through the default-sized atlases and
    // through layout.
    let face = Face::parse(sliver_over_a_crowded_row_font()).unwrap();
    let mut outline = Outline::new();
    face.outline(GlyphId(2), &mut outline).unwrap();
    assert!(outline.segments.len() > 48_000, "the glyph decodes in full");
    let mut fonts = FontLibrary::new();
    let id = fonts.add(face);
    let key = GlyphKey {
        face: id,
        glyph: GlyphId(2),
        size: 48.0,
        subpixel_x: 0.0,
    };
    for (name, config) in [
        ("plain", AtlasConfig::sdf(1024, 1024, 48.0, 6.0)),
        ("multi-channel", AtlasConfig::msdf(1024, 1024, 48.0, 6.0)),
    ] {
        // A fresh atlas each try: a glyph is rasterised once and then cached.
        timed(&format!("font glyph, {name} atlas"), &mut || {
            GlyphAtlas::new(config).glyph(&fonts, key);
        });
        let mut layout = TextLayout::new();
        let mut quads = Vec::new();
        timed(
            &format!("font glyph, {name} atlas, through layout"),
            &mut || {
                let style = TextStyle::new(id, 48.0);
                layout.layout(&fonts, "A", &style, &options(f32::INFINITY));
                let mut atlas = GlyphAtlas::new(config);
                layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
            },
        );
    }
}

#[test]
fn invisible_characters_take_no_room_and_separators_end_lines() {
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(128, 128));
    let mut quads = Vec::new();
    // Variation selectors, direction marks and isolates, joiners, tags, the
    // byte order mark, a control character: none has a glyph in this face,
    // none may be drawn as a missing-glyph box or widen the line.
    for hidden in [
        '\u{FE0F}',
        '\u{FE0E}',
        '\u{200E}',
        '\u{200F}',
        '\u{2066}',
        '\u{2069}',
        '\u{202A}',
        '\u{200D}',
        '\u{180E}',
        '\u{E0001}',
        '\u{E0020}',
        '\u{FEFF}',
        '\u{034F}',
        '\u{0007}',
    ] {
        let text = format!("a{hidden}b");
        layout.layout(&fonts, &text, &style, &options(f32::INFINITY));
        assert_eq!(layout.width(), 12.0, "U+{:04X}", hidden as u32);
        assert_eq!(
            layout.glyphs()[1].kind,
            GlyphKind::ZeroWidth,
            "U+{:04X}",
            hidden as u32
        );
        quads.clear();
        layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
        assert_eq!(quads.len(), 2, "U+{:04X}", hidden as u32);
    }
    // Every kind of line end ends a line; CR LF is one of them, not two.
    let text = "a\u{2028}b\u{2029}c\u{0085}d\u{000B}e\u{000C}f\rg\r\nh\ni";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    assert_eq!(layout.lines().len(), 9);
    assert!(layout.lines()[..8].iter().all(|l| l.hard_break));
    assert_eq!(layout.width(), 6.0);
    let feeds = layout
        .glyphs()
        .iter()
        .filter(|g| g.kind == GlyphKind::Newline)
        .count();
    assert_eq!(feeds, 8);
}

#[test]
fn a_caret_at_a_wrap_knows_which_line_it_is_on() {
    // Thirty letters, eight to a line, nothing to hang at the wraps.
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "a".repeat(30);
    layout.layout(&fonts, &text, &style, &options(48.0));
    assert_eq!(layout.lines().len(), 4);
    let end = layout.line_end(2);
    assert_eq!(
        end,
        CaretPosition {
            index: 8,
            affinity: Affinity::Upstream
        }
    );
    let caret = layout.caret_at(end);
    assert_eq!(
        (caret.line, caret.x),
        (0, 48.0),
        "drawn at the end of the first line"
    );
    assert_eq!(layout.line_end(end), end, "End pressed again stays put");
    assert_eq!(layout.line_start(end).index, 0);
    assert_eq!(
        (layout.caret(8).line, layout.caret(8).x),
        (1, 0.0),
        "a bare index is downstream"
    );
    assert_eq!(layout.line_end(8).index, 16);
    // A click right of the first line lands at its end, not on the second.
    let hit = layout.hit_test(1000.0, 5.0);
    assert_eq!(hit, end);
    assert_eq!(layout.caret_at(hit).line, 0);
    // Vertical movement from an upstream position starts from its own line.
    assert_eq!(
        layout.caret_down(end, None),
        CaretPosition {
            index: 16,
            affinity: Affinity::Upstream
        }
    );
    assert_eq!(layout.caret_up(end, None).index, 0);
    assert_eq!(layout.caret_down(CaretPosition::from(29), None).index, 30);
    // At a hard break there is no second meaning.
    layout.layout(&fonts, "aa\naa", &style, &options(48.0));
    let upstream = CaretPosition {
        index: 3,
        affinity: Affinity::Upstream,
    };
    assert_eq!(layout.caret_at(upstream).line, 1);
    assert_eq!(layout.line_end(0), 2.into());
}

#[test]
fn a_caret_never_stops_between_a_letter_and_its_mark() {
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    // "e" + combining acute + "x", twice, on two lines. The test face has no
    // glyph for the accent, so it even has a width of its own here.
    let text = "e\u{0301}x\ne\u{0301}x";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    for x in 0..40 {
        for y in [5.0, 15.0] {
            let hit = layout.hit_test(x as f32 * 0.5, y).index;
            assert!(text.is_char_boundary(hit));
            assert_ne!(&text[hit..], "\u{0301}x", "x = {}", x as f32 * 0.5);
            assert!(
                !text[hit..].starts_with('\u{0301}'),
                "x = {}, index {hit}",
                x as f32 * 0.5
            );
        }
        let down = layout.caret_down(0, Some(x as f32 * 0.5)).index;
        assert!(!text[down..].starts_with('\u{0301}'));
        let up = layout.caret_up(text.len(), Some(x as f32 * 0.5)).index;
        assert!(!text[up..].starts_with('\u{0301}'));
    }
    assert_eq!(
        layout.hit_test(5.0, 5.0).index,
        3,
        "past the letter: after the mark"
    );

    // A mark that opens the text rides on nothing: it is a character of
    // its own, and clicking on it reaches the start, as `next_char` does.
    let text = "\u{0301}ab";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    let mut stops: Vec<usize> = (0..60)
        .map(|x| layout.hit_test(x as f32 * 0.5, 5.0).index)
        .collect();
    stops.dedup();
    let mut steps = vec![0];
    while let Some(&last) = steps.last().filter(|&&i| i < text.len()) {
        steps.push(next_char(text, last));
    }
    assert_eq!(stops, steps);
}

#[test]
fn end_of_a_line_wrapped_after_spaces_stays_in_the_box() {
    // At 10 px a letter is 6 px and a space 3: "aaaaaa" fills 36 of the 40
    // px, the five spaces after it hang past the box, and "bbbbbb" wraps.
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    layout.layout(&fonts, "aaaaaa     bbbbbb", &style, &options(40.0));
    assert_eq!(layout.lines().len(), 2);
    assert_eq!(layout.lines()[0].bytes, 0..11);
    let end = layout.line_end(0);
    assert_eq!(end.index, 6, "before the first hanging space");
    let caret = layout.caret_at(end);
    assert_eq!((caret.line, caret.x), (0, 36.0));
    assert_eq!(layout.line_end(end), end, "End again stays put");
    // A click right of the line lands there too.
    assert_eq!(layout.hit_test(100.0, 5.0), end);
}

#[test]
fn overflow_rules_hold_on_the_last_permitted_line() {
    let (fonts, face) = library();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    // Visible: only the line count limits the text; the line is not cut.
    let text = format!("{}\nbbb", "a".repeat(20));
    let one_line = LayoutOptions {
        wrap: Wrap::None,
        max_lines: 1,
        ..options(60.0)
    };
    layout.layout(&fonts, &text, &style, &one_line);
    assert_eq!(layout.lines().len(), 1);
    assert!(layout.truncated());
    assert_eq!(layout.width(), 120.0, "all twenty letters, past the box");
    assert_eq!(layout.lines()[0].bytes.end as usize, text.len());
    // Wrapped and visible: the last line is wrapped like any other.
    let text = "aaa aaa aaa aaa aaa";
    let two_lines = LayoutOptions {
        max_lines: 2,
        ..options(40.0)
    };
    layout.layout(&fonts, text, &style, &two_lines);
    assert_eq!((layout.lines().len(), layout.truncated()), (2, true));
    assert_eq!(layout.lines()[1].width, 39.0);
    // Clip and ellipsis cut the last line to the box.
    for overflow in [Overflow::Clip, Overflow::Ellipsis] {
        layout.layout(
            &fonts,
            text,
            &style,
            &LayoutOptions {
                overflow,
                ..two_lines
            },
        );
        assert!(layout.truncated() && layout.width() <= 40.0, "{overflow:?}");
    }
    // A box too narrow even for the ellipsis gets none: the line never
    // grows past the box to show one.
    let tiny = LayoutOptions {
        wrap: Wrap::None,
        overflow: Overflow::Ellipsis,
        ..options(3.0)
    };
    layout.layout(&fonts, text, &style, &tiny);
    assert!(layout.truncated());
    assert!(layout.width() <= 3.0, "{}", layout.width());
    assert!(
        layout
            .glyphs()
            .iter()
            .all(|g| g.kind != GlyphKind::Ellipsis)
    );
}

#[test]
fn bars_are_opaque_under_the_distance_field_formula() {
    let (fonts, face) = library();
    let mut layout = TextLayout::new();
    layout.layout(
        &fonts,
        "aa",
        &TextStyle::new(face, 10.0).underline(true),
        &options(f32::INFINITY),
    );
    let mut quads = Vec::new();
    for config in [
        AtlasConfig::sdf(128, 128, 40.0, 4.0),
        AtlasConfig::msdf(128, 128, 40.0, 4.0),
    ] {
        let mut atlas = GlyphAtlas::new(config);
        quads.clear();
        layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
        let bar = quads[2];
        // The bar samples the opaque block: texel 1.0.
        let alpha = ((1.0 - 0.5) * bar.distance_range + 0.5f32).clamp(0.0, 1.0);
        assert_eq!(alpha, 1.0, "range {}", bar.distance_range);
    }
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(128, 128));
    quads.clear();
    layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
    assert_eq!(
        quads[2].distance_range, 0.0,
        "a coverage atlas: the texel is the alpha"
    );
}

#[test]
fn a_full_atlas_says_so_and_does_not_try_again() {
    let (fonts, face) = library();
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(64, 64));
    atlas.begin_frame();
    let key = |size: f32| GlyphKey {
        face,
        glyph: GlyphId(2),
        size,
        subpixel_x: 0.0,
    };
    // Fill it within one frame, so that nothing may be evicted.
    let mut size = 20.0;
    while atlas.glyph(&fonts, key(size)).is_some() {
        size += 0.25;
    }
    assert_eq!(atlas.dropped_glyphs(), 1);
    let generation = atlas.generation();
    let placed = atlas.glyph_count();
    // Asking again is answered from memory: nothing is evicted, placed or
    // marked for upload on its account.
    atlas.clear_dirty();
    for _ in 0..5 {
        assert_eq!(atlas.glyph(&fonts, key(size)), None);
    }
    assert_eq!(atlas.dropped_glyphs(), 6);
    assert_eq!(
        (atlas.generation(), atlas.glyph_count()),
        (generation, placed)
    );
    assert_eq!(atlas.dirty_rects(), []);
    // A glyph larger than the atlas is dropped too; a space is not.
    assert_eq!(atlas.glyph(&fonts, key(900.0)), None);
    assert_eq!(atlas.dropped_glyphs(), 7);
    assert_eq!(
        atlas.glyph(
            &fonts,
            GlyphKey {
                glyph: GlyphId(1),
                ..key(20.0)
            }
        ),
        None
    );
    assert_eq!(atlas.dropped_glyphs(), 7);
    // The next frame may evict, and the glyph gets its place.
    atlas.begin_frame();
    assert_eq!(atlas.dropped_glyphs(), 0);
    assert!(atlas.glyph(&fonts, key(size)).is_some());
}

#[test]
fn hostile_arguments_are_answered_not_obeyed() {
    let (fonts, face) = library();
    let bad = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -1.0,
        0.0,
        1.0e30,
        f32::MAX,
    ];
    let f = fonts.face(face).unwrap();
    for v in bad {
        // Faces.
        let lm = f.line_metrics(v);
        assert!(lm.ascent.is_finite() || v.is_finite(), "{v}");
        if !v.is_finite() {
            assert_eq!((f.scale(v), lm.line_height), (0.0, 0.0));
        }
        // Atlases: any configuration is clamped to something usable, any
        // request answered.
        for config in [
            AtlasConfig {
                width: 0,
                height: u32::MAX,
                max_height: 3,
                ..AtlasConfig::sdf(1, 1, v, v)
            },
            AtlasConfig {
                padding: u32::MAX,
                subpixel_bins: 0,
                ..AtlasConfig::coverage(100, 100)
            },
            AtlasConfig {
                multi_channel: true,
                ..AtlasConfig::coverage(64, 64)
            },
        ] {
            let mut atlas = GlyphAtlas::new(AtlasConfig {
                width: config.width.min(256),
                height: config.height.min(256),
                max_height: config.max_height.min(256),
                ..config
            });
            for (size, sub) in [(v, 0.0), (12.0, v), (v, v)] {
                let key = GlyphKey {
                    face,
                    glyph: GlyphId(2),
                    size,
                    subpixel_x: sub,
                };
                let _ = atlas.glyph(&fonts, key);
                let _ = atlas.glyph(
                    &fonts,
                    GlyphKey {
                        face: FaceId(99),
                        ..key
                    },
                );
                let _ = atlas.glyph(
                    &fonts,
                    GlyphKey {
                        glyph: GlyphId(u16::MAX),
                        ..key
                    },
                );
            }
            assert_eq!(
                atlas.pixels().len(),
                (atlas.width() * atlas.height() * atlas.channels()) as usize
            );
        }
        // Layout: every number that a caller supplies.
        let mut layout = TextLayout::new();
        let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(128, 128));
        let mut quads = Vec::new();
        let mut rects = Vec::new();
        let text = "aaa a-b\taa\naaaa aa";
        for wrap in [Wrap::None, Wrap::Word, Wrap::Anywhere] {
            for overflow in [Overflow::Visible, Overflow::Clip, Overflow::Ellipsis] {
                let style = TextStyle::new(face, 10.0).letter_spacing(v).word_spacing(v);
                let cases = [
                    (
                        TextStyle::new(face, v),
                        LayoutOptions {
                            wrap,
                            overflow,
                            max_width: 40.0,
                            ..LayoutOptions::default()
                        },
                    ),
                    (
                        style,
                        LayoutOptions {
                            wrap,
                            overflow,
                            max_width: v,
                            max_height: v,
                            ..LayoutOptions::default()
                        },
                    ),
                    (
                        TextStyle::new(face, 10.0),
                        LayoutOptions {
                            wrap,
                            overflow,
                            max_width: 30.0,
                            line_spacing: v,
                            paragraph_spacing: v,
                            tab_width: v,
                            max_lines: 2,
                            align: Align::Justify,
                            vertical_align: VerticalAlign::Middle,
                            ..LayoutOptions::default()
                        },
                    ),
                ];
                for (style, options) in cases {
                    layout.layout(&fonts, text, &style, &options);
                    assert_ne!(layout.lines().len(), 0);
                    assert!(
                        layout
                            .glyphs()
                            .iter()
                            .all(|g| g.x.is_finite() && g.advance.is_finite()),
                        "{v} {wrap:?} {overflow:?}"
                    );
                    let _ = layout.layout_fit(&fonts, text, &style, &options, v);
                    quads.clear();
                    layout.build_quads(&fonts, &mut atlas, v, 3.0, &mut quads);
                    layout.build_quads(&fonts, &mut atlas, 3.0, v, &mut quads);
                    assert!(
                        quads.iter().all(|q| q.x0.is_finite() && q.y1.is_finite()),
                        "{v}"
                    );
                    let hit = layout.hit_test(v, v);
                    assert!(hit.index <= text.len());
                    let _ = (
                        layout.caret(usize::MAX),
                        layout.caret_up(hit, Some(v)),
                        layout.caret_down(hit, Some(v)),
                    );
                    let _ = (layout.line_start(usize::MAX), layout.line_end(usize::MAX));
                    let (far, near) = (usize::MAX, 0);
                    layout.selection_rects(far..near, &mut rects);
                    layout.selection_rects(0..usize::MAX, &mut rects);
                }
            }
        }
        let _ = measure(
            &fonts,
            text,
            &TextStyle::new(FaceId(77), v),
            &LayoutOptions::default(),
        );
    }
    // Indices past the text, inside characters, and reversed ranges.
    let text = "h\u{00E9}llo w\u{00F6}rld";
    for index in [0, 2, 7, text.len(), text.len() + 5, usize::MAX] {
        for moved in [
            next_char(text, index),
            prev_char(text, index),
            next_word(text, index),
            prev_word(text, index),
        ] {
            assert!(moved <= text.len() && text.is_char_boundary(moved));
        }
        let range = word_range(text, index);
        assert!(range.start <= range.end && range.end <= text.len());
    }
    // Libraries: ids that do not exist.
    let mut fonts = fonts;
    fonts.set_fallbacks(FaceId(9), &[FaceId(3), face]);
    fonts.set_fallbacks(face, &[FaceId(3), face, FaceId(u32::MAX)]);
    fonts.add_global_fallback(FaceId(12));
    assert_eq!(fonts.resolve(FaceId(9), 'A'), (FaceId(9), GlyphId(0)));
    assert_eq!(fonts.resolve(face, '!'), (face, GlyphId(0)));
    assert_eq!(
        FontLibrary::new().load(vec![0; 3]).unwrap_err(),
        FontError::Truncated
    );
}

#[test]
fn character_map_survives_a_cut_record_and_reads_only_ascii_from_a_roman_one() {
    // A format 6 subtable for 'A'..'C', listed first; the table claims four
    // records but the file ends where the fourth would be.
    let mut table = Vec::new();
    for v in [0u16, 4, 3, 1] {
        be16(&mut table, v);
    }
    be32(&mut table, 12);
    for v in [6u16, 16, 0, 0x41, 3, 2, 3, 4] {
        be16(&mut table, v);
    }
    let mut file = retable(&test_font(), 0x0001_0000, &[], &[]);
    // Point the directory's `cmap` record (the first: tags are sorted) at a
    // copy of the table placed at the very end of the file.
    let at = file.len() as u32;
    file.extend_from_slice(&table);
    assert_eq!(&file[12..16], b"cmap");
    file[20..24].copy_from_slice(&at.to_be_bytes());
    file[24..28].copy_from_slice(&(table.len() as u32).to_be_bytes());
    let face = Face::parse(file).unwrap();
    assert_eq!(
        face.glyph('B'),
        Some(GlyphId(3)),
        "the subtable found before the cut still counts"
    );

    // A Macintosh Roman subtable (platform 1): its upper half is not
    // Unicode, so only ASCII is read from it.
    let mut sub = Vec::new();
    for v in [0u16, 262, 0] {
        be16(&mut sub, v);
    }
    let mut bytes = [0u8; 256];
    bytes[usize::from(b'A')] = 2;
    bytes[0xE9] = 3;
    sub.extend_from_slice(&bytes);
    let mut cmap = Vec::new();
    for v in [0u16, 1, 1, 0] {
        be16(&mut cmap, v);
    }
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);
    let face = Face::parse(retable(
        &test_font(),
        0x0001_0000,
        &[b"cmap"],
        &[(b"cmap", cmap)],
    ))
    .unwrap();
    assert_eq!(face.glyph('A'), Some(GlyphId(2)));
    assert_eq!(
        face.glyph('\u{00E9}'),
        None,
        "0xE9 is not e-acute in that encoding"
    );
}

/// A small repeatable generator for the damage tests.
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> u32 {
        // Three shifts and exclusive-ors: enough to scatter test bytes.
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as u32
    }

    fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit.max(1)
    }
}

/// Runs everything a program would do with a face that parsed.
fn exercise(
    face: Face,
    round: usize,
    scratch: &mut (Outline, Rasterizer, GlyphBitmap, TextLayout),
) {
    let (outline, raster, bitmap, layout) = scratch;
    for g in 0..face.glyph_count().min(8) {
        let g = GlyphId(g);
        let _ = (face.advance(g), face.left_bearing(g), face.glyph_bounds(g));
        let _ = (face.kerning(g, GlyphId(3)), face.ligature(&[g, g, g]));
        if face.outline(g, outline).is_ok() {
            let b = outline.bounds();
            assert!(
                outline.is_empty() || b.is_some(),
                "a decoded outline is finite"
            );
            raster.rasterize(outline, face.scale(12.0), 0.3, 0.0, bitmap);
            // The fields are the slow ones unoptimised: every few rounds.
            if round % 4 == usize::from(g.0) % 4 {
                raster.distance_field(outline, face.scale(12.0), 2.0, bitmap);
            }
            if round % 16 == usize::from(g.0) {
                raster.multi_channel_distance_field(outline, face.scale(12.0), 2.0, bitmap);
            }
        }
    }
    let _ = (
        face.metrics(),
        face.line_metrics(14.0),
        face.family_name().len(),
    );
    let mut fonts = FontLibrary::new();
    let id = fonts.add(face);
    let boxed = LayoutOptions {
        max_width: 50.0,
        align: Align::Justify,
        ..LayoutOptions::default()
    };
    layout.layout(&fonts, "AB Ca-b\tq A", &TextStyle::new(id, 12.0), &boxed);
    if round.is_multiple_of(8) {
        let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(64, 64));
        let mut quads = Vec::new();
        layout.build_quads(&fonts, &mut atlas, 0.5, 0.5, &mut quads);
        let _ = (
            layout.hit_test(20.0, 5.0),
            layout.caret(4),
            layout.line_end(2),
        );
    }
}

#[test]
fn damaged_copies_of_both_outline_formats_never_panic() {
    // This runs with overflow checks on: an arithmetic slip anywhere in the
    // parsers, the decoders or the rasterisers is a failure here.
    let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
    let mut scratch = (
        Outline::new(),
        Rasterizer::new(),
        GlyphBitmap::new(),
        TextLayout::new(),
    );
    let (mut parsed, mut refused) = (0, 0);
    for (which, clean) in [test_font(), cff_font()].into_iter().enumerate() {
        for round in 0..1500 {
            let mut bad = clean.clone();
            // A few bytes changed anywhere, sometimes to the values that
            // hurt most, sometimes the file cut short.
            for _ in 0..=noise.below(4) {
                let at = noise.below(bad.len());
                bad[at] = match noise.below(4) {
                    0 => 0xFF,
                    1 => 0x00,
                    2 => 0x7F,
                    _ => noise.next() as u8,
                };
            }
            if noise.below(16) == 0 {
                bad.truncate(noise.below(bad.len()));
            }
            match Face::parse(bad) {
                Ok(face) => {
                    parsed += 1;
                    exercise(face, round, &mut scratch);
                }
                Err(_) => refused += 1,
            }
        }
        assert!(
            parsed > 300 * (which + 1),
            "most damage still parses: {parsed} of {}",
            parsed + refused
        );
    }
    assert!(refused > 100, "and some of it is refused: {refused}");
}

#[test]
fn random_charstrings_never_panic() {
    use Cs::{N, Op, Raw};
    let mut noise = Noise(0x0123_4567_89AB_CDEF);
    let mut outline = Outline::new();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let (mut drawn, mut refused) = (0, 0);
    // Every one-byte operator, the two-byte ones through the escape, and
    // numbers from tiny to the largest the format holds.
    let operators = [
        1u8, 3, 4, 5, 6, 7, 8, 10, 11, 14, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 29, 30, 31,
    ];
    let escapes = [
        3u8, 4, 5, 9, 10, 11, 12, 14, 15, 18, 20, 21, 22, 23, 24, 26, 27, 28, 29, 30, 34, 35, 36,
        37,
    ];
    for round in 0..2500usize {
        let mut code = vec![N(0), N(0), Op(21)];
        for _ in 0..=noise.below(40) {
            match noise.below(10) {
                0..=4 => code.push(N(match noise.below(6) {
                    0 => 32767,
                    1 => -32768,
                    2 => 0,
                    _ => (noise.next() % 2001) as i16 - 1000,
                })),
                5..=7 => code.push(Op(operators[noise.below(operators.len())])),
                8 => code.extend([Op(12), Raw(escapes[noise.below(escapes.len())])]),
                // A 16.16 number: 255 and four raw bytes.
                _ => {
                    code.push(Raw(255));
                    for _ in 0..4 {
                        code.push(Raw(noise.next() as u8));
                    }
                }
            }
        }
        code.push(Op(14));
        let face = Face::parse(cff_font_of(&code)).unwrap();
        match face.outline(GlyphId(1), &mut outline) {
            Ok(()) => {
                drawn += 1;
                assert!(outline.is_empty() || outline.bounds().is_some());
                raster.rasterize(&outline, face.scale(16.0), 0.0, 0.0, &mut bitmap);
                if round.is_multiple_of(8) {
                    raster.distance_field(&outline, face.scale(16.0), 3.0, &mut bitmap);
                    raster.multi_channel_distance_field(
                        &outline,
                        face.scale(16.0),
                        3.0,
                        &mut bitmap,
                    );
                }
            }
            Err(_) => refused += 1,
        }
    }
    assert!(
        drawn > 200 && refused > 200,
        "{drawn} drawn, {refused} refused"
    );
}

// ---------------------------------------------------------------------------
// Container, naming, metrics and outline edge cases.
// ---------------------------------------------------------------------------

/// The bytes of one table of a font file.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn table_of(font: &[u8], name: &[u8; 4]) -> Vec<u8> {
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    for i in 0..count {
        let rec = &font[12 + i * 16..28 + i * 16];
        if rec[..4] == name[..] {
            let offset = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
            let length = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
            return font[offset..offset + length].to_vec();
        }
    }
    panic!("no table {name:?}");
}

/// An `hhea` table with the given ascent and descent and the test font's glyph count.
fn hhea_with(ascent: i16, descent: i16, line_gap: i16) -> Vec<u8> {
    let mut hhea = table_of(&test_font(), b"hhea");
    hhea[4..6].copy_from_slice(&ascent.to_be_bytes());
    hhea[6..8].copy_from_slice(&descent.to_be_bytes());
    hhea[8..10].copy_from_slice(&line_gap.to_be_bytes());
    hhea
}

/// An `OS/2` table of `len` bytes with signed 16-bit fields set at offsets.
fn os2_with(len: usize, fields: &[(usize, i16)]) -> Vec<u8> {
    let mut t = vec![0u8; len];
    for &(at, v) in fields {
        t[at..at + 2].copy_from_slice(&v.to_be_bytes());
    }
    t
}

/// A `post` table of 32 bytes.
fn post_with(angle_degrees: i32, position: i16, thickness: i16, fixed_pitch: u32) -> Vec<u8> {
    let mut t = vec![0u8; 32];
    t[4..8].copy_from_slice(&(angle_degrees * 65536).to_be_bytes());
    t[8..10].copy_from_slice(&position.to_be_bytes());
    t[10..12].copy_from_slice(&thickness.to_be_bytes());
    t[12..16].copy_from_slice(&fixed_pitch.to_be_bytes());
    t
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// A `name` table from (platform, encoding, language, name id, bytes) records.
/// `extra_records` is added to the record count the header promises.
fn name_table(records: &[(u16, u16, u16, u16, Vec<u8>)], extra_records: u16) -> Vec<u8> {
    let mut t = Vec::new();
    be16(&mut t, 0);
    be16(&mut t, records.len() as u16 + extra_records);
    be16(&mut t, 6 + records.len() as u16 * 12);
    let mut offset = 0u16;
    for (platform, encoding, language, id, bytes) in records {
        for v in [
            *platform,
            *encoding,
            *language,
            *id,
            bytes.len() as u16,
            offset,
        ] {
            be16(&mut t, v);
        }
        offset += bytes.len() as u16;
    }
    for (.., bytes) in records {
        t.extend_from_slice(bytes);
    }
    t
}

fn with_tables(drop: &[&[u8; 4]], add: &[(&[u8; 4], Vec<u8>)]) -> Face {
    Face::parse(retable(&test_font(), 0x0001_0000, drop, add)).unwrap()
}

#[test]
fn error_messages_name_what_is_wrong() {
    let cases: [(FontError, &str); 10] = [
        (
            FontError::Truncated,
            "the font file ends before a structure it promises",
        ),
        (
            FontError::BadMagic,
            "not a TrueType, OpenType or collection file",
        ),
        (
            FontError::BadOffset { table: *b"glyf" },
            "table 'glyf' lies outside the file",
        ),
        (
            FontError::MissingTable { table: *b"head" },
            "required table 'head' is absent",
        ),
        (
            FontError::BadTable { table: *b"gl\x01f" },
            "table 'gl?f' contradicts the format",
        ),
        (
            FontError::Unsupported { what: "colour" },
            "unsupported: colour",
        ),
        (
            FontError::FaceIndexOutOfRange,
            "the collection has no face at that index",
        ),
        (
            FontError::GlyphOutOfRange,
            "glyph index past the face's glyph count",
        ),
        (
            FontError::TooComplex,
            "glyph nests or repeats components past the budget",
        ),
        (
            FontError::BadGlyph,
            "glyph outline data contradicts the format",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
    // A space is printable in a tag; other control bytes are not.
    assert_eq!(
        FontError::BadTable { table: *b"OS/ " }.to_string(),
        "table 'OS/ ' contradicts the format"
    );
}

/// A collection of `faces` faces that all point at one copy of `font`.
fn collection(font: &[u8], faces: u32) -> Vec<u8> {
    let header = 12 + faces as usize * 4;
    let mut file = b"ttcf".to_vec();
    be32(&mut file, 0x0001_0000);
    be32(&mut file, faces);
    for _ in 0..faces {
        be32(&mut file, header as u32);
    }
    let mut copy = font.to_vec();
    let tables = usize::from(u16::from_be_bytes([copy[4], copy[5]]));
    for i in 0..tables {
        let at = 12 + i * 16 + 8;
        let offset = u32::from_be_bytes(copy[at..at + 4].try_into().unwrap()) + header as u32;
        copy[at..at + 4].copy_from_slice(&offset.to_be_bytes());
    }
    file.extend(copy);
    file
}

#[test]
fn collections_are_counted_and_loaded_face_by_face() {
    let font = test_font();
    let ttc = collection(&font, 3);
    assert_eq!(Face::count_faces(&ttc), Ok(3));
    assert_eq!(Face::count_faces(&font), Ok(1));
    for index in 0..3 {
        let face = Face::parse_index(ttc.clone(), index).unwrap();
        assert_eq!(face.glyph('A'), Some(GlyphId(2)), "face {index}");
    }
    assert_eq!(
        Face::parse_index(ttc.clone(), 3).unwrap_err(),
        FontError::FaceIndexOutOfRange
    );

    let mut fonts = FontLibrary::new();
    assert!(fonts.is_empty());
    let ids = fonts.load_collection(ttc.clone()).unwrap();
    assert_eq!(ids.len(), 3);
    assert_eq!(fonts.len(), 3);
    assert!(!fonts.is_empty());
    assert!(fonts.face(ids[2]).is_some());

    // A collection cut inside its header or pointing at nonsense is refused by name.
    assert_eq!(Face::count_faces(&ttc[..10]), Err(FontError::Truncated));
    assert_eq!(Face::count_faces(&ttc[..12]), Err(FontError::Truncated));
    assert_eq!(
        Face::parse_index(ttc[..14].to_vec(), 0).unwrap_err(),
        FontError::Truncated,
        "the offset record is cut"
    );
    let mut far = ttc.clone();
    far[12..16].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    assert_eq!(
        Face::parse_index(far, 0).unwrap_err(),
        FontError::Truncated,
        "the face lies outside the file"
    );
    let mut wrong = ttc.clone();
    let inner = 12 + 3 * 4;
    wrong[inner..inner + 4].copy_from_slice(b"RIFF");
    assert_eq!(
        Face::parse_index(wrong.clone(), 0).unwrap_err(),
        FontError::BadMagic
    );
    let before = fonts.len();
    assert_eq!(
        fonts.load_collection(wrong).unwrap_err(),
        FontError::BadMagic
    );
    assert_eq!(fonts.len(), before, "a refused collection adds nothing");

    // A collection of faces that are not fonts: the library stays as it was.
    let mut hollow = collection(&font, 1);
    let at = 12 + 4;
    hollow[at + 4..at + 6].copy_from_slice(&0u16.to_be_bytes());
    assert_eq!(
        fonts.load_collection(hollow).unwrap_err(),
        FontError::MissingTable { table: *b"head" }
    );
    assert_eq!(fonts.len(), before);

    // More faces than the library accepts in one file.
    let mut huge = b"ttcf".to_vec();
    be32(&mut huge, 0x0001_0000);
    be32(&mut huge, 257);
    be32(&mut huge, 16);
    be32(&mut huge, 0x0001_0000);
    assert_eq!(Face::count_faces(&huge), Ok(257));
    assert_eq!(
        fonts.load_collection(huge).unwrap_err(),
        FontError::Unsupported {
            what: "a collection of more than 256 faces"
        }
    );
}

#[test]
fn files_over_a_gibibyte_and_variable_outlines_are_refused_by_name() {
    // Zero pages are never touched, so the allocation costs nothing.
    let huge = vec![0u8; (1 << 30) + 1];
    assert_eq!(
        Face::parse(huge).unwrap_err(),
        FontError::Unsupported {
            what: "a font file larger than 1 GiB"
        }
    );
    let variable = retable(
        &test_font(),
        0x4F54_544F,
        &[b"glyf", b"loca"],
        &[(b"CFF2", vec![0; 8])],
    );
    assert_eq!(
        Face::parse(variable).unwrap_err(),
        FontError::Unsupported {
            what: "variable PostScript (CFF2) outlines"
        }
    );
}

#[test]
fn a_font_with_neither_outline_table_is_refused() {
    let bare = retable(&test_font(), 0x0001_0000, &[b"glyf", b"loca"], &[]);
    assert_eq!(
        Face::parse(bare).unwrap_err(),
        FontError::MissingTable { table: *b"glyf" }
    );
}

#[test]
fn the_os2_table_decides_the_weight_style_and_vertical_metrics() {
    // Typographic metrics win when the face asks for them.
    let os2 = os2_with(
        96,
        &[
            (0, 2),
            (4, 650),
            (26, 60),
            (28, 300),
            (62, 0x80 | 0x01 | 0x20),
            (68, 900),
            (70, -300),
            (72, 50),
            (74, 1100),
            (76, 400),
            (86, 480),
            (88, 680),
        ],
    );
    let face = with_tables(&[], &[(b"OS/2", os2)]);
    let m = face.metrics();
    assert_eq!(
        (m.ascent, m.descent, m.line_gap),
        (900.0, -300.0, 50.0),
        "typographic metrics"
    );
    assert_eq!((m.x_height, m.cap_height), (480.0, 680.0));
    assert_eq!((m.strikeout_position, m.strikeout_thickness), (300.0, 60.0));
    assert_eq!(face.weight(), 650);
    assert!(face.is_italic() && face.is_bold());

    // Without the flag the horizontal header is kept.
    let os2 = os2_with(96, &[(0, 1), (62, 0), (68, 900), (70, -300), (72, 50)]);
    let face = with_tables(&[], &[(b"OS/2", os2)]);
    let m = face.metrics();
    assert_eq!((m.ascent, m.descent, m.line_gap), (800.0, -200.0, 0.0));
    assert_eq!(
        (m.x_height, m.cap_height),
        (500.0, 700.0),
        "version 1 has no heights: estimated"
    );
    assert_eq!(
        (m.strikeout_thickness, m.strikeout_position),
        (50.0, 275.0),
        "no strikeout in the table: estimated from the x-height"
    );
    assert!(!face.is_italic() && !face.is_bold());

    // A face whose horizontal header is empty takes the typographic metrics anyway.
    let hhea = hhea_with(0, 0, 0);
    let os2 = os2_with(96, &[(62, 0), (68, 700), (70, -250), (72, 10)]);
    let face = with_tables(&[b"hhea"], &[(b"hhea", hhea.clone()), (b"OS/2", os2)]);
    let m = face.metrics();
    assert_eq!((m.ascent, m.descent, m.line_gap), (700.0, -250.0, 10.0));

    // Then the Windows metrics, whose descent is stored as a positive number.
    let os2 = os2_with(96, &[(62, 0), (74, 950), (76, 270)]);
    let face = with_tables(&[b"hhea"], &[(b"hhea", hhea.clone()), (b"OS/2", os2)]);
    assert_eq!(
        (face.metrics().ascent, face.metrics().descent),
        (950.0, -270.0)
    );

    // Then a guess from the em.
    let face = with_tables(&[b"hhea"], &[(b"hhea", hhea)]);
    assert_eq!(
        (face.metrics().ascent, face.metrics().descent),
        (800.0, -200.0)
    );

    // A positive descent in the horizontal header means the same as a negative one.
    let face = with_tables(&[b"hhea"], &[(b"hhea", hhea_with(750, 250, 0))]);
    assert_eq!(
        (face.metrics().ascent, face.metrics().descent),
        (750.0, -250.0)
    );

    // A table cut short is read as far as it goes; the weight is clamped.
    let face = with_tables(&[], &[(b"OS/2", os2_with(6, &[(4, 1500)]))]);
    assert_eq!(face.weight(), 1000);
    assert_eq!(face.metrics().ascent, 800.0);
    let face = with_tables(&[], &[(b"OS/2", os2_with(6, &[(4, 0)]))]);
    assert_eq!(face.weight(), 1);
    let face = with_tables(&[], &[(b"OS/2", os2_with(4, &[]))]);
    assert_eq!(
        face.weight(),
        400,
        "no weight field: the head table's style decides"
    );
    // Version 2 with only part of the table keeps the estimated heights.
    let face = with_tables(&[], &[(b"OS/2", os2_with(80, &[(0, 2), (62, 0)]))]);
    assert_eq!(face.metrics().x_height, 500.0);
}

#[test]
fn the_post_table_gives_the_slant_underline_and_pitch() {
    let face = with_tables(&[], &[(b"post", post_with(-12, -100, 40, 1))]);
    let m = face.metrics();
    assert_eq!(m.italic_angle, -12.0);
    assert_eq!(m.underline_thickness, 40.0);
    assert_eq!(
        m.underline_position, -120.0,
        "the table gives the top of the bar, the metric its centre"
    );
    assert!(face.is_monospace());

    // A zero thickness keeps the estimates; a short table is ignored.
    let face = with_tables(&[], &[(b"post", post_with(0, -100, 0, 0))]);
    assert_eq!(face.metrics().underline_thickness, 50.0);
    assert_eq!(face.metrics().underline_position, -100.0);
    assert!(!face.is_monospace());
    let face = with_tables(&[], &[(b"post", vec![0; 8])]);
    assert_eq!(face.metrics().italic_angle, 0.0);
    // The mac style bits of the head table are the fallback for bold and italic.
    let mut head = table_of(&test_font(), b"head");
    head[44..46].copy_from_slice(&3u16.to_be_bytes());
    let face = with_tables(&[b"head"], &[(b"head", head)]);
    assert!(face.is_bold() && face.is_italic());
    assert_eq!(face.weight(), 700);
}

#[test]
fn names_prefer_windows_english_and_survive_odd_records() {
    let records = vec![
        // A name whose string lies outside the table is skipped.
        (3, 1, 0x0409, 2, vec![0, 65]),
        (1, 0, 0, 1, b"Mac Family".to_vec()),
        (0, 3, 0, 1, utf16("Uni Family")),
        (3, 1, 0x0407, 1, utf16("German Family")),
        (3, 1, 0x0409, 1, utf16("Win Family")),
        (3, 1, 0x0409, 3, utf16("Unique id")),
        (2, 0, 0, 1, b"ISO".to_vec()),
        (1, 0, 0, 2, b"Caf\xE9".to_vec()),
        (3, 1, 0x0409, 4, vec![0xD8, 0x00, 0, 65]),
    ];
    let mut table = name_table(&records, 0);
    // Make the first record's string run past the table end.
    let record = 6;
    table[record + 8..record + 10].copy_from_slice(&200u16.to_be_bytes());
    let face = with_tables(&[], &[(b"name", table)]);
    assert_eq!(face.family_name(), "Win Family");
    assert_eq!(face.style_name(), "Caf?", "non-ASCII Mac Roman bytes");
    assert_eq!(face.full_name(), "\u{FFFD}A");
}

#[test]
fn a_name_table_promising_more_records_than_the_file_holds_is_read_as_far_as_it_goes() {
    let table = name_table(&[(3, 1, 0x0409, 1, utf16("Cut Short"))], 5000);
    let face = with_tables(&[], &[(b"name", table)]);
    assert_eq!(face.family_name(), "Cut Short");
    assert_eq!(face.style_name(), "");
    assert!(face.has_glyph('a'));
    assert!(!face.has_glyph('1'));
}

// ---------------------------------------------------------------------------
// OpenType layout tables assembled in memory.
// ---------------------------------------------------------------------------

fn u16s(v: &[u16]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn i16s(v: &[i16]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn coverage1(glyphs: &[u16]) -> Vec<u8> {
    let mut t = u16s(&[1, glyphs.len() as u16]);
    t.extend(u16s(glyphs));
    t
}

/// Coverage format 2 from (first glyph, last glyph, index of the first) ranges.
fn coverage2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut t = u16s(&[2, ranges.len() as u16]);
    for r in ranges {
        t.extend(u16s(&[r.0, r.1, r.2]));
    }
    t
}

fn classdef1(first: u16, classes: &[u16]) -> Vec<u8> {
    let mut t = u16s(&[1, first, classes.len() as u16]);
    t.extend(u16s(classes));
    t
}

fn classdef2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut t = u16s(&[2, ranges.len() as u16]);
    for r in ranges {
        t.extend(u16s(&[r.0, r.1, r.2]));
    }
    t
}

/// A pair-adjustment subtable, format 1: for each covered glyph a set of
/// (second glyph, value record) pairs sorted by second glyph.
fn pair_format1(cov: &[u8], sets: &[Vec<(u16, Vec<i16>)>], format1: u16) -> Vec<u8> {
    let header = 10 + 2 * sets.len();
    let mut offsets = Vec::new();
    let mut body = cov.to_vec();
    for set in sets {
        offsets.push((header + body.len()) as u16);
        body.extend(u16s(&[set.len() as u16]));
        for (second, values) in set {
            body.extend(u16s(&[*second]));
            body.extend(i16s(values));
        }
    }
    let mut t = u16s(&[1, header as u16, format1, 0, sets.len() as u16]);
    t.extend(u16s(&offsets));
    t.extend(body);
    t
}

/// A pair-adjustment subtable, format 2, with its class matrix.
fn pair_format2(
    (cov, class1, class2): (&[u8], &[u8], &[u8]),
    (count1, count2): (u16, u16),
    format1: u16,
    records: &[i16],
) -> Vec<u8> {
    let cov_at = 16 + records.len() * 2;
    let class1_at = cov_at + cov.len();
    let class2_at = class1_at + class1.len();
    let mut t = u16s(&[
        2,
        cov_at as u16,
        format1,
        0,
        class1_at as u16,
        class2_at as u16,
        count1,
        count2,
    ]);
    t.extend(i16s(records));
    t.extend_from_slice(cov);
    t.extend_from_slice(class1);
    t.extend_from_slice(class2);
    t
}

/// A lookup of `kind` holding `subs`.
fn lookup(kind: u16, subs: &[Vec<u8>]) -> Vec<u8> {
    let header = 6 + 2 * subs.len();
    let mut offsets = Vec::new();
    let mut body = Vec::new();
    for s in subs {
        offsets.push((header + body.len()) as u16);
        body.extend_from_slice(s);
    }
    let mut t = u16s(&[kind, 0, subs.len() as u16]);
    t.extend(u16s(&offsets));
    t.extend(body);
    t
}

/// An extension lookup (`extension` kind) whose subtables are `subs` of `inner` kind.
fn extension_lookup(extension: u16, inner: u16, subs: &[Vec<u8>]) -> Vec<u8> {
    let header = 6 + 2 * subs.len();
    let mut offsets = Vec::new();
    let mut ext = Vec::new();
    let mut body = Vec::new();
    for (i, s) in subs.iter().enumerate() {
        let here = header + 8 * i;
        offsets.push(here as u16);
        let target = header + 8 * subs.len() + body.len();
        ext.extend(u16s(&[1, inner]));
        be32(&mut ext, (target - here) as u32);
        body.extend_from_slice(s);
    }
    let mut t = u16s(&[extension, 0, subs.len() as u16]);
    t.extend(u16s(&offsets));
    t.extend(ext);
    t.extend(body);
    t
}

/// A script with a default language system listing `features`.
fn script_default(features: &[u16], required: u16) -> Vec<u8> {
    let mut t = u16s(&[4, 0, 0, required, features.len() as u16]);
    t.extend(u16s(features));
    t
}

/// A script with no default language system and one named language.
fn script_language(features: &[u16], required: u16) -> Vec<u8> {
    let mut t = u16s(&[0, 1]);
    t.extend_from_slice(b"ENG ");
    t.extend(u16s(&[10, 0, required, features.len() as u16]));
    t.extend(u16s(features));
    t
}

/// A script list from (tag, script) pairs.
fn script_list_of(scripts: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut list = u16s(&[scripts.len() as u16]);
    let mut body = Vec::new();
    let header = 2 + 6 * scripts.len();
    for (tag, script) in scripts {
        list.extend_from_slice(tag);
        list.extend(u16s(&[(header + body.len()) as u16]));
        body.extend_from_slice(script);
    }
    list.extend(body);
    list
}

/// A `GPOS` or `GSUB` table from a script list and features (tag and
/// lookup indices) and lookups.
fn otl_with_script_list(
    script_list: &[u8],
    features: &[([u8; 4], Vec<u16>)],
    lookups: &[Vec<u8>],
) -> Vec<u8> {
    let mut feature_list = u16s(&[features.len() as u16]);
    let mut body = Vec::new();
    let header = 2 + 6 * features.len();
    for (tag, indices) in features {
        feature_list.extend_from_slice(tag);
        feature_list.extend(u16s(&[(header + body.len()) as u16]));
        body.extend(u16s(&[0, indices.len() as u16]));
        body.extend(u16s(indices));
    }
    feature_list.extend(body);

    let mut lookup_list = u16s(&[lookups.len() as u16]);
    let mut body = Vec::new();
    let header = 2 + 2 * lookups.len();
    for l in lookups {
        lookup_list.extend(u16s(&[(header + body.len()) as u16]));
        body.extend_from_slice(l);
    }
    lookup_list.extend(body);

    let mut t = Vec::new();
    be32(&mut t, 0x0001_0000);
    let script_at = 10;
    let feature_at = script_at + script_list.len();
    let lookup_at = feature_at + feature_list.len();
    t.extend(u16s(&[
        script_at as u16,
        feature_at as u16,
        lookup_at as u16,
    ]));
    t.extend_from_slice(script_list);
    t.extend(feature_list);
    t.extend(lookup_list);
    t
}

fn otl_table(
    scripts: &[([u8; 4], Vec<u8>)],
    features: &[([u8; 4], Vec<u16>)],
    lookups: &[Vec<u8>],
) -> Vec<u8> {
    otl_with_script_list(&script_list_of(scripts), features, lookups)
}

fn kern_feature_table(lookups: &[Vec<u8>]) -> Vec<u8> {
    let all: Vec<u16> = (0..lookups.len() as u16).collect();
    otl_table(
        &[(*b"DFLT", script_default(&[0], 0xFFFF))],
        &[(*b"kern", all)],
        lookups,
    )
}

fn kerning_of(face: &Face, a: u16, b: u16) -> f32 {
    face.kerning(GlyphId(a), GlyphId(b))
}

#[test]
fn pair_adjustments_read_both_formats_and_add_across_lookups() {
    // Lookup 0: format 1 pairs. The second subtable also moves the first
    // glyph (an x-placement field precedes the advance); the third has fewer
    // pair sets than glyphs covered; the fourth is a format nobody defines.
    let direct = lookup(
        2,
        &[
            pair_format1(
                &coverage1(&[2]),
                &[vec![(3, vec![-80]), (4, vec![-10])]],
                0x0004,
            ),
            pair_format1(&coverage1(&[3]), &[vec![(2, vec![7, -60])]], 0x0005),
            pair_format1(&coverage1(&[3, 4]), &[vec![(4, vec![-33])]], 0x0004),
            u16s(&[3, 10, 0, 0, 0, 1, 1, 2]),
        ],
    );
    // Lookup 1 reaches its class-based subtable through an extension.
    let matrix = extension_lookup(
        9,
        2,
        &[pair_format2(
            (
                &coverage2(&[(2, 3, 0)]),
                &classdef1(2, &[1, 2]),
                &classdef2(&[(4, 4, 1), (5, 5, 5)]),
            ),
            (3, 2),
            0x0004,
            &[0, 0, 0, -5, 0, -7],
        )],
    );
    let face = with_tables(
        &[b"kern"],
        &[(b"GPOS", kern_feature_table(&[direct, matrix]))],
    );
    assert_eq!(kerning_of(&face, 2, 3), -80.0);
    assert_eq!(
        kerning_of(&face, 2, 4),
        -15.0,
        "-10 from the pairs, -5 from the classes"
    );
    assert_eq!(
        kerning_of(&face, 3, 2),
        -60.0,
        "the advance, not the placement"
    );
    assert_eq!(
        kerning_of(&face, 3, 4),
        -40.0,
        "-33, then -7 from the classes"
    );
    assert_eq!(
        kerning_of(&face, 4, 3),
        0.0,
        "covered but past the last pair set"
    );
    assert_eq!(
        kerning_of(&face, 2, 5),
        0.0,
        "a class the matrix does not have"
    );
    assert_eq!(kerning_of(&face, 5, 2), 0.0, "not a left glyph at all");
    assert_eq!(
        kerning_of(&face, 2, 3),
        -80.0,
        "the same answer from the cache"
    );
    assert_eq!(kerning_of(&face, 2, 1), 0.0);
    // The table replaced the `kern` table, which would have said -100 for (2, 3).
    assert_eq!(kerning_of(&Face::parse(test_font()).unwrap(), 2, 3), -100.0);
}

#[test]
fn the_script_and_language_decide_which_lookups_apply() {
    let kern = |value: i16| {
        lookup(
            2,
            &[pair_format1(
                &coverage1(&[2]),
                &[vec![(3, vec![value])]],
                0x0004,
            )],
        )
    };
    let lookups = [kern(-1), kern(-2), kern(-4), kern(-8), kern(-16)];
    let features = [
        (*b"kern", vec![0u16]),
        (*b"kern", vec![1, 1]),
        (*b"mark", vec![2]),
        (*b"kern", vec![3, 9]),
        (*b"kern", vec![4]),
    ];
    let value_for = |scripts: &[([u8; 4], Vec<u8>)]| {
        let face = with_tables(
            &[b"kern"],
            &[(b"GPOS", otl_table(scripts, &features, &lookups))],
        );
        kerning_of(&face, 2, 3)
    };
    // Only the scripts the engine shapes are read when the font has any of them.
    assert_eq!(
        value_for(&[
            (*b"arab", script_default(&[0], 0xFFFF)),
            (*b"latn", script_default(&[1, 7], 0xFFFF)),
        ]),
        -2.0
    );
    // Duplicated indices and features of other tags change nothing.
    assert_eq!(
        value_for(&[(*b"grek", script_default(&[1, 2], 0xFFFF))]),
        -2.0
    );
    // A script without a default language uses its first named one.
    assert_eq!(
        value_for(&[(*b"cyrl", script_language(&[3], 0xFFFF))]),
        -8.0
    );
    // A required feature counts, an out-of-range index does not.
    assert_eq!(
        value_for(&[(*b"DFLT", script_default(&[3], 4))]),
        -24.0,
        "-8 and -16"
    );
    // With no known script the first one is used.
    assert_eq!(
        value_for(&[
            (*b"arab", script_default(&[0], 0xFFFF)),
            (*b"hebr", script_default(&[1], 0xFFFF)),
        ]),
        -1.0
    );
    // A script with neither is skipped, and the next one is read.
    assert_eq!(
        value_for(&[
            (*b"latn", u16s(&[0, 0])),
            (*b"DFLT", script_default(&[4], 0xFFFF)),
        ]),
        -16.0
    );
}

#[test]
fn a_script_list_that_repeats_itself_cannot_stall_the_parser() {
    // 10000 script records all pointing at one script that lists thirty
    // features: far more work than the parser allows itself. The lookups
    // found before the budget ran out still apply.
    let kern = lookup(
        2,
        &[pair_format1(
            &coverage1(&[2]),
            &[vec![(3, vec![-9])]],
            0x0004,
        )],
    );
    let script = script_default(&[0; 30], 0xFFFF);
    let mut list = u16s(&[10_000]);
    for _ in 0..10_000 {
        list.extend_from_slice(b"DFLT");
        list.extend(u16s(&[2 + 6 * 10_000]));
    }
    list.extend(script);
    let table = otl_with_script_list(&list, &[(*b"kern", vec![0])], &[kern]);
    let face = with_tables(&[b"kern"], &[(b"GPOS", table)]);
    assert_eq!(kerning_of(&face, 2, 3), -9.0);
}

#[test]
fn coverage_tables_of_every_shape_mark_the_glyphs_that_kern() {
    let pair = |cov: Vec<u8>| lookup(2, &[pair_format1(&cov, &[vec![(3, vec![-1])]], 0x0004)]);
    let marked = |cov: Vec<u8>| {
        let face = with_tables(&[b"kern"], &[(b"GPOS", kern_feature_table(&[pair(cov)]))]);
        (0..=9u16)
            .filter(|&g| face.layout.kerns(g))
            .collect::<Vec<_>>()
    };
    assert_eq!(marked(coverage1(&[2, 5])), [2, 5]);
    assert_eq!(marked(coverage2(&[(1, 3, 0), (7, 8, 3)])), [1, 2, 3, 7, 8]);
    assert_eq!(
        marked(coverage2(&[(6, 4, 0), (2, 2, 0)])),
        [2],
        "a range that ends before it starts is skipped"
    );
    assert_eq!(
        marked(u16s(&[3, 1, 2])),
        Vec::<u16>::new(),
        "an unknown format"
    );
    // Counts that promise more than the file holds are read as far as they go.
    assert!(marked(u16s(&[1, 60_000, 4])).contains(&4));
    assert!(marked(u16s(&[2, 60_000, 3, 3, 0])).contains(&3));
    assert_eq!(marked(u16s(&[2, 2, 3])), Vec::<u16>::new());

    // Ranges spanning more glyphs than the parser will walk mean "any glyph".
    let all: Vec<(u16, u16, u16)> = (0..40).map(|_| (0, 65535, 0)).collect();
    let face = with_tables(
        &[b"kern"],
        &[(b"GPOS", kern_feature_table(&[pair(coverage2(&all))]))],
    );
    assert!(face.layout.kerns(0) && face.layout.kerns(33_333) && face.layout.kerns(65_535));
    assert_eq!(kerning_of(&face, 2, 3), 0.0);
}

/// A `kern` table in the Apple layout, from subtables of (flags, format, pairs).
type KernPairs = Vec<(u16, u16, i16)>;

fn apple_kern(subtables: &[(u8, u8, KernPairs)]) -> Vec<u8> {
    let mut t = Vec::new();
    be32(&mut t, 0x0001_0000);
    be32(&mut t, subtables.len() as u32);
    for (flags, format, pairs) in subtables {
        be32(&mut t, 16 + pairs.len() as u32 * 6);
        t.extend([*flags, *format]);
        be16(&mut t, 0);
        be16(&mut t, pairs.len() as u16);
        t.extend([0u8; 6]);
        for &(l, r, v) in pairs {
            be16(&mut t, l);
            be16(&mut t, r);
            bei16(&mut t, v);
        }
    }
    t
}

#[test]
fn both_kern_table_layouts_are_read_and_foreign_subtables_are_skipped() {
    let apple = apple_kern(&[
        (0x80, 0, vec![(2, 3, -500)]),
        (0, 2, vec![(2, 3, -400)]),
        (0, 0, vec![(2, 3, -40), (3, 2, -30), (3, 4, -20)]),
    ]);
    let face = with_tables(&[b"kern"], &[(b"kern", apple.clone())]);
    assert_eq!(kerning_of(&face, 2, 3), -40.0);
    assert_eq!(kerning_of(&face, 3, 4), -20.0);
    assert_eq!(kerning_of(&face, 4, 3), 0.0);
    assert!(face.layout.kerns(3) && !face.layout.kerns(4));

    // A subtable that claims more pairs than the table has is cut to what is there.
    let mut cut = apple.clone();
    cut.truncate(cut.len() - 6);
    let face = with_tables(&[b"kern"], &[(b"kern", cut)]);
    assert_eq!(kerning_of(&face, 2, 3), -40.0);

    // A length that runs off the table, or is too short to be one, ends the walk.
    let mut runaway = apple_kern(&[(0, 0, vec![(2, 3, -40)]), (0, 0, vec![(2, 3, -90)])]);
    runaway[8..12].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    let face = with_tables(&[b"kern"], &[(b"kern", runaway)]);
    assert_eq!(kerning_of(&face, 2, 3), -40.0);
    let mut tiny = apple_kern(&[(0, 0, vec![(2, 3, -40)]), (0, 0, vec![(2, 3, -90)])]);
    tiny[8..12].copy_from_slice(&4u32.to_be_bytes());
    let face = with_tables(&[b"kern"], &[(b"kern", tiny)]);
    assert_eq!(kerning_of(&face, 2, 3), -40.0);

    // The Windows layout: a vertical or foreign-format subtable is ignored and
    // a subtable shorter than its own header ends the list.
    let windows = |subtables: &[(u16, u16, u16)]| {
        let mut t = Vec::new();
        be16(&mut t, 0);
        be16(&mut t, subtables.len() as u16);
        for &(coverage, length, value) in subtables {
            be16(&mut t, 0);
            be16(&mut t, length);
            be16(&mut t, coverage);
            be16(&mut t, 1);
            t.extend([0u8; 6]);
            be16(&mut t, 2);
            be16(&mut t, 3);
            be16(&mut t, value);
        }
        t
    };
    let table = windows(&[
        (0x0000, 20, 0xFFB0),
        (0x0101, 20, 0xFFB0),
        (0x0001, 20, 0xFFD8),
    ]);
    let face = with_tables(&[b"kern"], &[(b"kern", table)]);
    assert_eq!(kerning_of(&face, 2, 3), -40.0);
    let table = windows(&[(0x0001, 5, 0xFFD8), (0x0001, 20, 0xFFB0)]);
    let face = with_tables(&[b"kern"], &[(b"kern", table)]);
    assert_eq!(
        kerning_of(&face, 2, 3),
        -40.0,
        "the second subtable is never reached"
    );
    // A table that is neither layout is no kerning at all.
    let face = with_tables(&[b"kern"], &[(b"kern", u16s(&[7, 7, 7, 7]))]);
    assert_eq!(kerning_of(&face, 2, 3), 0.0);
}

#[test]
fn more_kerning_pairs_than_the_parser_will_index_mean_every_glyph_may_kern() {
    // 31 subtables, each claiming 65535 pairs that overlap one zero-filled
    // body: over two million pairs, past the work the parser allows.
    let mut table = Vec::new();
    be16(&mut table, 0);
    be16(&mut table, 31);
    for _ in 0..31 {
        for v in [0u16, 14, 1, 65535, 0, 0, 0] {
            be16(&mut table, v);
        }
    }
    table.resize(table.len() + 400_000, 0);
    let face = with_tables(&[b"kern"], &[(b"kern", table)]);
    assert!(face.layout.kerns(1) && face.layout.kerns(40_000));
    assert_eq!(kerning_of(&face, 1000, 2000), 0.0);
}

/// A ligature subtable: coverage, and per covered glyph a set of
/// (ligature glyph, the components after the first).
fn ligature_sub(cov: &[u8], sets: &[Vec<(u16, Vec<u16>)>]) -> Vec<u8> {
    let header = 6 + 2 * sets.len();
    let mut offsets = Vec::new();
    let mut body = cov.to_vec();
    for set in sets {
        offsets.push((header + body.len()) as u16);
        let set_header = 2 + 2 * set.len();
        let mut inner = Vec::new();
        let mut positions = Vec::new();
        for (glyph, rest) in set {
            positions.push((set_header + inner.len()) as u16);
            inner.extend(u16s(&[*glyph, rest.len() as u16 + 1]));
            inner.extend(u16s(rest));
        }
        body.extend(u16s(&[set.len() as u16]));
        body.extend(u16s(&positions));
        body.extend(inner);
    }
    let mut t = u16s(&[1, header as u16, sets.len() as u16]);
    t.extend(u16s(&offsets));
    t.extend(body);
    t
}

fn liga_table(lookups: &[Vec<u8>]) -> Vec<u8> {
    let all: Vec<u16> = (0..lookups.len() as u16).collect();
    otl_table(
        &[(*b"latn", script_default(&[0], 0xFFFF))],
        &[(*b"liga", all)],
        lookups,
    )
}

#[test]
fn ligatures_replace_the_longest_listed_match_that_the_glyphs_allow() {
    let first = ligature_sub(
        &coverage1(&[2, 3]),
        &[vec![
            (3, vec![]),
            (5, vec![3, 4]),
            (4, vec![3]),
            (9, vec![1]),
        ]],
    );
    let second = ligature_sub(&coverage1(&[4]), &[vec![(1, vec![4])]]);
    let face = with_tables(
        &[],
        &[(b"GSUB", liga_table(&[lookup(4, &[first, second])]))],
    );
    let g = |v: &[u16]| v.iter().map(|&x| GlyphId(x)).collect::<Vec<_>>();
    assert_eq!(face.ligature(&g(&[2, 3, 4])), Some((GlyphId(5), 3)));
    assert_eq!(face.ligature(&g(&[2, 3])), Some((GlyphId(4), 2)));
    assert_eq!(face.ligature(&g(&[2, 3, 1])), Some((GlyphId(4), 2)));
    assert_eq!(
        face.ligature(&g(&[2, 4])),
        None,
        "no listed ligature starts 2, 4"
    );
    assert_eq!(
        face.ligature(&g(&[2, 1])),
        None,
        "the ligature glyph is not in the face"
    );
    assert_eq!(face.ligature(&g(&[2])), None, "nothing to combine with");
    assert_eq!(
        face.ligature(&g(&[3, 2])),
        None,
        "covered, but it has no set"
    );
    assert_eq!(face.ligature(&g(&[4, 4])), Some((GlyphId(1), 2)));
    assert_eq!(face.ligature(&g(&[5, 5])), None);
    assert_eq!(face.ligature(&[]), None);
    assert!(face.starts_ligature(GlyphId(2)) && face.starts_ligature(GlyphId(4)));
    assert!(!face.starts_ligature(GlyphId(5)));
}

#[test]
fn ligature_lookups_may_sit_behind_extensions_and_broken_ones_are_ignored() {
    let sub = ligature_sub(&coverage1(&[2]), &[vec![(5, vec![3])]]);
    let extended = extension_lookup(7, 4, std::slice::from_ref(&sub));
    let face = with_tables(&[], &[(b"GSUB", liga_table(&[extended]))]);
    assert_eq!(
        face.ligature(&[GlyphId(2), GlyphId(3)]),
        Some((GlyphId(5), 2))
    );

    // An extension that points outside the file, one that names another
    // lookup type, a subtable of an unknown format, and a lookup of the
    // wrong type.
    let mut far = extension_lookup(7, 4, std::slice::from_ref(&sub));
    far[6 + 2 + 4..6 + 2 + 8].copy_from_slice(&0x00FF_FFFFu32.to_be_bytes());
    let mut other = extension_lookup(7, 4, std::slice::from_ref(&sub));
    other[6 + 2 + 2..6 + 2 + 4].copy_from_slice(&1u16.to_be_bytes());
    let mut odd = ligature_sub(&coverage1(&[2]), &[vec![(5, vec![3])]]);
    odd[0..2].copy_from_slice(&2u16.to_be_bytes());
    let lookups = [far, other, lookup(4, &[odd]), lookup(1, &[sub])];
    let face = with_tables(&[], &[(b"GSUB", liga_table(&lookups))]);
    assert_eq!(face.ligature(&[GlyphId(2), GlyphId(3)]), None);

    // A coverage of every glyph is worth a flag, not a loop over every glyph.
    let all: Vec<(u16, u16, u16)> = (0..40).map(|_| (0, 65535, 0)).collect();
    let wide = ligature_sub(&coverage2(&all), &[vec![], vec![], vec![(5, vec![3])]]);
    let face = with_tables(&[], &[(b"GSUB", liga_table(&[lookup(4, &[wide])]))]);
    assert!(face.starts_ligature(GlyphId(0)) && face.starts_ligature(GlyphId(1234)));
    assert_eq!(
        face.ligature(&[GlyphId(2), GlyphId(3)]),
        Some((GlyphId(5), 2))
    );
}

// ---------------------------------------------------------------------------
// Glyph records, character maps, metrics tables and fallbacks.
// ---------------------------------------------------------------------------

/// The font with a 32-bit `loca` table (and the head flag that says so).
fn with_long_loca(font: &[u8]) -> Vec<u8> {
    let mut head = table_of(font, b"head");
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    let loca: Vec<u8> = table_of(font, b"loca")
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|w| (u32::from(u16::from_be_bytes(*w)) * 2).to_be_bytes())
        .collect();
    retable(
        font,
        0x0001_0000,
        &[b"head", b"loca"],
        &[(b"head", head), (b"loca", loca)],
    )
}

/// A font whose glyph records may exceed what a 16-bit `loca` can address.
fn test_font_long(glyphs: &[Vec<u8>]) -> Vec<u8> {
    let base = test_font_with(
        glyphs
            .iter()
            .map(|_| Vec::new())
            .collect::<Vec<_>>()
            .as_slice(),
    );
    let mut head = table_of(&base, b"head");
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for g in glyphs {
        be32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
        glyf.resize(glyf.len().next_multiple_of(4), 0);
    }
    be32(&mut loca, glyf.len() as u32);
    retable(
        &base,
        0x0001_0000,
        &[b"head", b"loca", b"glyf"],
        &[(b"head", head), (b"loca", loca), (b"glyf", glyf)],
    )
}

/// One component record of a composite glyph.
fn component(flags: u16, glyph: u16, args: &[u8]) -> Vec<u8> {
    let mut c = Vec::new();
    be16(&mut c, flags);
    be16(&mut c, glyph);
    c.extend_from_slice(args);
    c
}

fn composite_of(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut g = Vec::new();
    bei16(&mut g, -1);
    for v in [0i16, 0, 1000, 1000] {
        bei16(&mut g, v);
    }
    for p in parts {
        g.extend_from_slice(p);
    }
    g
}

fn outline_of(face: &Face, glyph: u16) -> Result<Outline, FontError> {
    let mut outline = Outline::new();
    face.outline(GlyphId(glyph), &mut outline).map(|()| outline)
}

#[test]
fn a_thirty_two_bit_loca_table_gives_the_same_outlines() {
    let short = test_font();
    let long = with_long_loca(&short);
    let (short, long) = (Face::parse(short).unwrap(), Face::parse(long).unwrap());
    for glyph in 0..6 {
        let a = outline_of(&short, glyph).unwrap();
        let b = outline_of(&long, glyph).unwrap();
        assert_eq!(a.segments, b.segments, "glyph {glyph}");
        assert_eq!(
            short.glyph_bounds(GlyphId(glyph)),
            long.glyph_bounds(GlyphId(glyph))
        );
    }
    assert!(!outline_of(&long, 3).unwrap().is_empty());
    // A format flag that is neither 0 nor 1 is refused.
    let mut head = table_of(&test_font(), b"head");
    head[50..52].copy_from_slice(&2i16.to_be_bytes());
    let odd = retable(&test_font(), 0x0001_0000, &[b"head"], &[(b"head", head)]);
    assert_eq!(
        Face::parse(odd).unwrap_err(),
        FontError::BadTable { table: *b"head" }
    );
}

#[test]
fn glyph_records_that_do_not_fit_the_file_are_refused_by_name() {
    let face = Face::parse(test_font()).unwrap();
    assert_eq!(
        outline_of(&face, 6).unwrap_err(),
        FontError::GlyphOutOfRange
    );
    assert_eq!(
        outline_of(&face, u16::MAX).unwrap_err(),
        FontError::GlyphOutOfRange
    );
    // A record that ends past the table, and one too short to hold a header.
    let loca = |end0: u16| {
        let mut loca = table_of(&test_font(), b"loca");
        loca[2..4].copy_from_slice(&end0.to_be_bytes());
        retable(&test_font(), 0x0001_0000, &[b"loca"], &[(b"loca", loca)])
    };
    let face = Face::parse(loca(0x7000)).unwrap();
    assert_eq!(outline_of(&face, 0).unwrap_err(), FontError::BadGlyph);
    assert_eq!(face.glyph_bounds(GlyphId(0)), None);
    let face = Face::parse(loca(2)).unwrap();
    assert_eq!(outline_of(&face, 0).unwrap_err(), FontError::BadGlyph);
}

#[test]
fn contours_whose_ends_run_backwards_are_refused() {
    let mut glyph = simple_glyph(&[&[(0, 0, true), (0, 9, true)], &[(5, 5, true), (9, 5, true)]]);
    // The end points 1 and 3 become 3 and 1.
    glyph[10..12].copy_from_slice(&3u16.to_be_bytes());
    glyph[12..14].copy_from_slice(&1u16.to_be_bytes());
    let face = Face::parse(test_font_with(&[glyph])).unwrap();
    assert_eq!(outline_of(&face, 0).unwrap_err(), FontError::BadGlyph);
}

#[test]
fn a_contour_of_only_off_curve_points_starts_halfway_between_two_of_them() {
    let ring: &[(i16, i16, bool)] = &[
        (0, 0, false),
        (200, 0, false),
        (200, 200, false),
        (0, 200, false),
    ];
    let face = Face::parse(test_font_with(&[simple_glyph(&[ring])])).unwrap();
    let outline = outline_of(&face, 0).unwrap();
    let p = Point::new;
    assert_eq!(outline.segments.len(), 4);
    assert_eq!(outline.segments[0].start(), p(0.0, 100.0));
    assert_eq!(
        outline.segments[0],
        Segment::Quad(p(0.0, 100.0), p(0.0, 0.0), p(100.0, 0.0))
    );
    assert_eq!(outline.segments[3].end(), p(0.0, 100.0));
}

#[test]
fn components_can_scale_each_axis_and_be_placed_by_matching_points() {
    let square = 0u16;
    let words = 0x0001u16;
    let xy = 0x0002u16;
    let more = 0x0020u16;
    let xy_scale = 0x0040u16;
    let mut half_and_double = Vec::new();
    for v in [0i16, 0] {
        bei16(&mut half_and_double, v);
    }
    bei16(&mut half_and_double, 8192);
    bei16(&mut half_and_double, 32767);
    let matched = |anchor: i16, mark: i16| {
        let mut args = Vec::new();
        bei16(&mut args, anchor);
        bei16(&mut args, mark);
        composite_of(&[
            component(words | xy | more, square, &[0, 0, 0, 0]),
            component(words, square, &args),
        ])
    };
    let glyphs = [
        simple_glyph(&[SQUARE]),
        composite_of(&[component(words | xy | xy_scale, square, &half_and_double)]),
        // The second square's corner 0 lands on the first square's corner 2.
        matched(2, 0),
        matched(40, 0),
        matched(0, 40),
    ];
    let face = Face::parse(test_font_with(&glyphs)).unwrap();
    let b = outline_of(&face, 1).unwrap().bounds().unwrap();
    assert_eq!((b.x_min, b.y_min, b.x_max), (0.0, 0.0, 250.0));
    assert!((b.y_max - 1400.0).abs() < 0.1, "{}", b.y_max);
    let joined = outline_of(&face, 2).unwrap();
    let b = joined.bounds().unwrap();
    assert_eq!(
        (b.x_min, b.y_min, b.x_max, b.y_max),
        (0.0, 0.0, 1000.0, 1400.0)
    );
    assert_eq!(joined.contour_ends.len(), 2);
    assert!(
        joined
            .segments
            .iter()
            .any(|s| s.start() == Point::new(500.0, 700.0)),
        "the second square starts on the first one's corner"
    );
    for glyph in [3, 4] {
        assert_eq!(
            outline_of(&face, glyph).unwrap_err(),
            FontError::BadGlyph,
            "a point that is not there"
        );
    }
}

#[test]
fn outlines_that_grow_past_the_budgets_are_refused_by_name() {
    // A contour of 30000 points is 30000 segments: one is fine, two are not.
    let zigzag: Vec<(i16, i16, bool)> = (0..30_000)
        .map(|i| (if i % 2 == 0 { 0 } else { 100 }, (i % 400) as i16, true))
        .collect();
    let long = simple_glyph(&[&zigzag]);
    // A single glyph of 32767 one-point contours has no segments at all
    // but 32767 points; four of them are past the point budget.
    let dust: Vec<[(i16, i16, bool); 1]> =
        (0..32_767).map(|i| [(i as i16 % 500, 0, true)]).collect();
    let refs: Vec<&[(i16, i16, bool)]> = dust.iter().map(|c| &c[..]).collect();
    let many_points = simple_glyph(&refs);
    let huge: Vec<(i16, i16, bool)> = (0..65_000)
        .map(|i| (if i % 2 == 0 { 0 } else { 100 }, (i % 400) as i16, true))
        .collect();
    let words_xy = 0x0001 | 0x0002;
    let place = [0u8; 4];
    let glyphs = [
        long,
        composite_of(&[
            component(words_xy | 0x0020, 0, &place),
            component(words_xy, 0, &place),
        ]),
        many_points,
        composite_of(&[
            component(words_xy | 0x0020, 2, &place),
            component(words_xy | 0x0020, 2, &place),
            component(words_xy | 0x0020, 2, &place),
            component(words_xy, 2, &place),
        ]),
        simple_glyph(&[&huge]),
        composite_of(&vec![component(words_xy | 0x0020, 1, &place); 600]),
    ];
    let face = Face::parse(test_font_long(&glyphs)).unwrap();
    let one = outline_of(&face, 0);
    assert!(one.is_ok(), "{:?}", one.err());
    assert!(one.unwrap().segments.len() > 29_000);
    assert_eq!(outline_of(&face, 1).unwrap_err(), FontError::TooComplex);
    assert_eq!(outline_of(&face, 2).unwrap().segments, []);
    assert_eq!(outline_of(&face, 3).unwrap_err(), FontError::TooComplex);
    assert_eq!(outline_of(&face, 4).unwrap_err(), FontError::TooComplex);
    // More components than the budget allows, though none is deep.
    assert_eq!(outline_of(&face, 5).unwrap_err(), FontError::TooComplex);
}

#[test]
fn translating_an_outline_from_a_segment_moves_every_kind_of_segment() {
    let p = Point::new;
    let mut outline = Outline::new();
    outline.move_to(p(0.0, 0.0));
    outline.line_to(p(10.0, 0.0));
    outline.quad_to(p(15.0, 5.0), p(10.0, 10.0));
    outline.cubic_to(p(5.0, 15.0), p(0.0, 15.0), p(0.0, 10.0));
    outline.close();
    let before = outline.segments.clone();
    outline.translate_from(1, 100.0, -1.0);
    assert_eq!(outline.segments[0], before[0], "earlier segments stay");
    assert_eq!(
        outline.segments[1],
        Segment::Quad(p(110.0, -1.0), p(115.0, 4.0), p(110.0, 9.0))
    );
    assert_eq!(
        outline.segments[2],
        Segment::Cubic(p(110.0, 9.0), p(105.0, 14.0), p(100.0, 14.0), p(100.0, 9.0))
    );
    assert_eq!(outline.segments[3].start(), p(100.0, 9.0));
}

/// A cmap of several records, each (platform, encoding, subtable).
fn cmap_of(records: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    let mut t = u16s(&[0, records.len() as u16]);
    let mut offset = 4 + 8 * records.len();
    for (platform, encoding, sub) in records {
        t.extend(u16s(&[*platform, *encoding]));
        be32(&mut t, offset as u32);
        offset += sub.len();
    }
    for (.., sub) in records {
        t.extend_from_slice(sub);
    }
    t
}

/// A format 6 subtable mapping `first..` to `glyphs`.
fn trimmed(first: u16, glyphs: &[u16]) -> Vec<u8> {
    let mut t = u16s(&[
        6,
        10 + glyphs.len() as u16 * 2,
        0,
        first,
        glyphs.len() as u16,
    ]);
    t.extend(u16s(glyphs));
    t
}

#[test]
fn the_best_unicode_character_map_is_chosen_and_unknown_formats_are_passed_over() {
    let face =
        |records: &[(u16, u16, Vec<u8>)]| with_tables(&[b"cmap"], &[(b"cmap", cmap_of(records))]);
    // Format 2 is not read: the next best record wins.
    let f = face(&[
        (3, 10, u16s(&[2, 6, 0])),
        (3, 1, trimmed(0x41, &[3])),
        (1, 0, trimmed(0x41, &[2])),
    ]);
    assert_eq!(f.glyph('A'), Some(GlyphId(3)));
    // The Unicode platform's full-repertoire encodings beat Windows BMP.
    for encoding in [4, 6] {
        let f = face(&[
            (3, 1, trimmed(0x41, &[3])),
            (0, encoding, trimmed(0x41, &[4])),
        ]);
        assert_eq!(f.glyph('A'), Some(GlyphId(4)), "encoding {encoding}");
    }
    // Windows BMP beats the older Unicode encodings.
    let f = face(&[(0, 3, trimmed(0x41, &[4])), (3, 1, trimmed(0x41, &[3]))]);
    assert_eq!(f.glyph('A'), Some(GlyphId(3)));
    // Encodings of other platforms are not Unicode and are not chosen.
    let f = face(&[(2, 1, trimmed(0x41, &[4]))]);
    assert_eq!(f.glyph('A'), None);
    // Without any map nothing has a glyph.
    let none = Face::parse(retable(&test_font(), 0x0001_0000, &[b"cmap"], &[])).unwrap();
    assert_eq!(none.glyph('A'), None);
    assert!(!none.has_glyph(' '));
}

#[test]
fn side_bearings_come_from_the_metrics_and_then_the_trailing_array() {
    // Three full metrics, then a bearing for each of the remaining glyphs;
    // the last full advance serves the glyphs after it.
    let mut hmtx = Vec::new();
    for (advance, bearing) in [(500u16, 5i16), (600, 6), (700, 7)] {
        be16(&mut hmtx, advance);
        bei16(&mut hmtx, bearing);
    }
    for bearing in [11i16, 22] {
        bei16(&mut hmtx, bearing);
    }
    let mut hhea = table_of(&test_font(), b"hhea");
    hhea[34..36].copy_from_slice(&3u16.to_be_bytes());
    let face = with_tables(&[b"hhea", b"hmtx"], &[(b"hhea", hhea), (b"hmtx", hmtx)]);
    assert_eq!(face.advance(GlyphId(1)), 600.0);
    assert_eq!(face.advance(GlyphId(4)), 700.0);
    assert_eq!(face.advance(GlyphId(6)), 0.0, "past the last glyph");
    assert_eq!(face.left_bearing(GlyphId(0)), 5.0);
    assert_eq!(face.left_bearing(GlyphId(2)), 7.0);
    assert_eq!(face.left_bearing(GlyphId(3)), 11.0);
    assert_eq!(face.left_bearing(GlyphId(4)), 22.0);
    assert_eq!(face.left_bearing(GlyphId(5)), 0.0, "the array ends there");
    assert_eq!(face.left_bearing(GlyphId(60)), 0.0);
}

#[test]
fn a_symbol_character_map_finds_characters_in_the_private_use_area() {
    let sub = trimmed(0xF041, &[3]);
    let mut cmap = u16s(&[0, 1, 3, 0]);
    be32(&mut cmap, 12);
    cmap.extend(sub);
    let face = with_tables(&[b"cmap"], &[(b"cmap", cmap)]);
    assert_eq!(face.glyph('A'), Some(GlyphId(3)));
    assert_eq!(face.glyph('B'), None);
}

#[test]
fn fallback_faces_are_tried_in_order_then_the_global_ones() {
    let mapped = |first: char, glyph: u16| {
        let mut cmap = u16s(&[0, 1, 3, 1]);
        be32(&mut cmap, 12);
        cmap.extend(trimmed(first as u16, &[glyph]));
        Face::parse(retable(
            &test_font(),
            0x0001_0000,
            &[b"cmap"],
            &[(b"cmap", cmap)],
        ))
        .unwrap()
    };
    let mut fonts = FontLibrary::new();
    let main = fonts.add(mapped('A', 2));
    let first = fonts.add(mapped('X', 3));
    let second = fonts.add(mapped('X', 4));
    let last = fonts.add(mapped('Y', 5));
    fonts.set_fallbacks(main, &[first, second, main, FaceId(99)]);
    fonts.add_global_fallback(last);
    fonts.add_global_fallback(last);
    fonts.add_global_fallback(FaceId(99));
    assert_eq!(fonts.resolve(main, 'A'), (main, GlyphId(2)));
    assert_eq!(
        fonts.resolve(main, 'X'),
        (first, GlyphId(3)),
        "the chain's order"
    );
    assert_eq!(fonts.resolve(main, 'Y'), (last, GlyphId(5)));
    assert_eq!(fonts.resolve(main, 'Z'), (main, GlyphId(0)));
    // A face with no chain of its own still reaches the global fallback;
    // an unknown face resolves to its own missing glyph.
    assert_eq!(fonts.resolve(second, 'Y'), (last, GlyphId(5)));
    assert_eq!(fonts.resolve(FaceId(99), 'Z'), (FaceId(99), GlyphId(0)));
    fonts.set_fallbacks(main, &[]);
    assert_eq!(fonts.resolve(main, 'X'), (main, GlyphId(0)));
    fonts.set_fallbacks(FaceId(99), &[first]);
}

#[test]
fn word_motion_from_whitespace_skips_it() {
    assert_eq!(next_word("  ab cd", 0), 2);
    assert_eq!(next_word("  ", 0), 2);
    assert_eq!(next_word("ab", 2), 2);
}

#[test]
fn class_matrices_handle_glyphs_outside_their_class_tables() {
    // The left class table starts at glyph 3, so glyph 2 is class 0. The
    // right class table holds ranges to be searched on both sides, and an
    // unknown format elsewhere means class 0.
    let ranges = classdef2(&[(2, 2, 1), (4, 4, 1), (6, 6, 2), (8, 9, 1)]);
    let matrix = |class1: Vec<u8>, class2: Vec<u8>| {
        let sub = pair_format2(
            (
                &coverage2(&[(2, 2, 0), (4, 4, 1), (6, 6, 2)]),
                &class1,
                &class2,
            ),
            (2, 3),
            0x0004,
            &[-1, -2, -3, -10, -20, -30],
        );
        Face::parse(retable(
            &test_font(),
            0x0001_0000,
            &[b"kern"],
            &[(b"GPOS", kern_feature_table(&[lookup(2, &[sub])]))],
        ))
        .unwrap()
    };
    let face = matrix(classdef1(3, &[1, 1]), ranges.clone());
    assert_eq!(kerning_of(&face, 2, 2), -2.0, "class 0 against class 1");
    assert_eq!(kerning_of(&face, 2, 6), -3.0);
    assert_eq!(kerning_of(&face, 2, 4), -2.0);
    assert_eq!(
        kerning_of(&face, 2, 5),
        -1.0,
        "an unlisted glyph is class 0"
    );
    assert_eq!(
        kerning_of(&face, 4, 2),
        -20.0,
        "glyph 4 is in the left table"
    );
    assert_eq!(
        kerning_of(&face, 6, 6),
        -3.0,
        "glyph 6 is past the left table: class 0"
    );
    let face = matrix(u16s(&[3, 0]), ranges);
    assert_eq!(
        kerning_of(&face, 4, 5),
        -1.0,
        "an unknown class table is class 0"
    );
    // Class tables in range format searched from the left of the list.
    let face = matrix(classdef2(&[(2, 2, 0), (4, 4, 1)]), classdef2(&[(2, 2, 1)]));
    assert_eq!(kerning_of(&face, 2, 2), -2.0);
    assert_eq!(kerning_of(&face, 4, 2), -20.0);
}

#[test]
fn a_subtable_that_applies_with_no_advance_blocks_the_ones_after_it() {
    let placement_only = pair_format1(&coverage1(&[2]), &[vec![(3, vec![5])]], 0x0001);
    let advance = pair_format1(&coverage1(&[2]), &[vec![(3, vec![-80])]], 0x0004);
    let unreadable_coverage = {
        let mut sub = pair_format1(&coverage1(&[2]), &[vec![(3, vec![-70])]], 0x0004);
        let at = usize::from(u16::from_be_bytes([sub[2], sub[3]]));
        sub[at..at + 2].copy_from_slice(&3u16.to_be_bytes());
        sub
    };
    let face = with_tables(
        &[b"kern"],
        &[(
            b"GPOS",
            kern_feature_table(&[
                lookup(2, &[placement_only, advance.clone()]),
                lookup(2, &[unreadable_coverage, advance]),
            ]),
        )],
    );
    // The first lookup answers 0 and stops; the second skips its unreadable
    // subtable and applies the next.
    assert_eq!(kerning_of(&face, 2, 3), -80.0);
}

#[test]
fn lookups_with_more_subtables_than_are_kept_stop_at_the_limits() {
    // One subtable listed many times over: the parser keeps 512 pair
    // subtables (64 ligature subtables) and stops listing at 1024.
    let pair = pair_format1(&coverage1(&[2]), &[vec![(3, vec![-9])]], 0x0004);
    let mut lookup_bytes = u16s(&[2, 0, 1100]);
    lookup_bytes.extend(u16s(&vec![6 + 2 * 1100u16; 1100]));
    lookup_bytes.extend(pair);
    let face = with_tables(
        &[b"kern"],
        &[(b"GPOS", kern_feature_table(&[lookup_bytes]))],
    );
    assert_eq!(kerning_of(&face, 2, 3), -9.0);

    let sub = ligature_sub(&coverage1(&[2]), &[vec![(5, vec![3])]]);
    let mut lookup_bytes = u16s(&[4, 0, 100]);
    lookup_bytes.extend(u16s(&[6 + 2 * 100u16; 100]));
    lookup_bytes.extend(sub);
    let face = with_tables(&[], &[(b"GSUB", liga_table(&[lookup_bytes]))]);
    assert_eq!(
        face.ligature(&[GlyphId(2), GlyphId(3)]),
        Some((GlyphId(5), 2))
    );
}

// ---------------------------------------------------------------------------
// PostScript outlines: CID-keyed fonts, dictionary encodings, subroutines.
// ---------------------------------------------------------------------------

/// The font as a CID-keyed OpenType font: its glyphs choose among font
/// dictionaries, each with its own local subroutines (`None` for none).
/// `top_prefix` and `top_suffix` surround the dictionary's own entries.
fn cff_cid_font(
    glyphs: &[Vec<u8>],
    locals: &[Option<Vec<u8>>],
    fd_select: &[u8],
    top_prefix: &[u8],
    top_suffix: &[u8],
) -> Vec<u8> {
    let offset = |v: usize| {
        let mut b = vec![29];
        be32(&mut b, v as u32);
        b
    };
    let top = |cs: usize, fda: usize, fds: usize| {
        let mut t = top_prefix.to_vec();
        t.extend(offset(cs));
        t.push(17);
        t.extend(offset(fda));
        t.extend([12, 36]);
        t.extend(offset(fds));
        t.extend([12, 37]);
        t.extend_from_slice(top_suffix);
        t
    };
    let header = vec![1u8, 0, 4, 1];
    let names = cff_index(&[b"T".to_vec()]);
    let strings = cff_index(&[]);
    let global = cff_index(&[]);
    let char_strings = cff_index(glyphs);
    let top_len = cff_index(&[top(0, 0, 0)]).len();
    let dict_of = |size: usize, at: usize| {
        // An operator this crate does not read comes first.
        let mut d = vec![139, 13];
        d.extend(offset(size));
        d.extend(offset(at));
        d.push(18);
        d
    };
    let fd_dummy: Vec<Vec<u8>> = locals.iter().map(|_| dict_of(0, 0)).collect();
    let fd_len = cff_index(&fd_dummy).len();

    let cs_at = header.len() + names.len() + top_len + strings.len() + global.len();
    let select_at = cs_at + char_strings.len();
    let array_at = select_at + fd_select.len();
    let mut next = array_at + fd_len;
    let mut dicts = Vec::new();
    let mut tail = Vec::new();
    for local in locals {
        match local {
            Some(subrs) => {
                let mut private = offset(6);
                private.push(19);
                dicts.push(dict_of(private.len(), next));
                next += private.len() + subrs.len();
                tail.extend(private);
                tail.extend_from_slice(subrs);
            }
            None => dicts.push(dict_of(0, next)),
        }
    }
    let mut cff = header;
    cff.extend(names);
    cff.extend(cff_index(&[top(cs_at, array_at, select_at)]));
    cff.extend(strings);
    cff.extend(global);
    cff.extend(char_strings);
    cff.extend_from_slice(fd_select);
    cff.extend(cff_index(&dicts));
    cff.extend(tail);
    retable(
        &test_font(),
        0x4F54_544F,
        &[b"glyf", b"loca"],
        &[(b"CFF ", cff)],
    )
}

/// Six glyphs: each draws through local subroutine 0 after a move to the origin.
fn calling_glyphs() -> Vec<Vec<u8>> {
    use Cs::{N, Op};
    let glyph = charstring(&[N(0), N(0), Op(21), N(-107), Op(10), Op(14)]);
    vec![glyph; 6]
}

fn corner_of(face: &Face, glyph: u16) -> Result<(f32, f32), FontError> {
    outline_of(face, glyph).map(|o| {
        let b = o.bounds().unwrap();
        (b.x_max, b.y_max)
    })
}

#[test]
fn each_glyph_of_a_cid_keyed_font_uses_the_subroutines_of_its_dictionary() {
    use Cs::{N, Op};
    let wide = cff_index(&[charstring(&[N(700), N(500), N(-700), Op(7), Op(11)])]);
    let small = cff_index(&[charstring(&[N(300), N(200), N(-300), Op(7), Op(11)])]);
    let locals = [Some(wide), Some(small)];
    let build = |select: &[u8]| {
        Face::parse(cff_cid_font(&calling_glyphs(), &locals, select, &[], &[])).unwrap()
    };

    // Format 0: one dictionary number per glyph.
    let face = build(&[0, 0, 1, 0, 1, 0, 1]);
    let sizes: Vec<_> = (0..6).map(|g| corner_of(&face, g).unwrap()).collect();
    let (a, b) = ((500.0, 700.0), (200.0, 300.0));
    assert_eq!(sizes, [a, b, a, b, a, b]);

    // Format 3: ranges of glyphs, found by binary search.
    let mut ranges = vec![3u8];
    be16(&mut ranges, 3);
    for (first, dict) in [(0u16, 0u8), (2, 1), (4, 0)] {
        be16(&mut ranges, first);
        ranges.push(dict);
    }
    be16(&mut ranges, 6);
    let face = build(&ranges);
    let sizes: Vec<_> = (0..6).map(|g| corner_of(&face, g).unwrap()).collect();
    assert_eq!(sizes, [a, a, b, b, a, a]);

    // A dictionary number the font does not have leaves the glyph without
    // subroutines, so the call is refused; so is an unknown or cut-off map.
    let face = build(&[0, 0, 9, 0, 0, 0, 0]);
    assert_eq!(corner_of(&face, 2), Ok(a));
    assert_eq!(corner_of(&face, 1).unwrap_err(), FontError::BadGlyph);
    let face = build(&[7, 1, 1, 1, 1, 1, 1]);
    assert_eq!(
        corner_of(&face, 3),
        Ok(a),
        "an unknown map means dictionary 0"
    );
    let face = build(&[0, 1]);
    assert_eq!(corner_of(&face, 0), Ok(b));
    let mut cut = vec![3u8];
    be16(&mut cut, 3);
    let face = build(&cut);
    assert_eq!(corner_of(&face, 4), Ok(a));

    // A dictionary without a Private entry has no subroutines either.
    let face = Face::parse(cff_cid_font(
        &calling_glyphs(),
        &[None],
        &[0, 0, 0, 0, 0, 0, 0],
        &[],
        &[],
    ))
    .unwrap();
    assert_eq!(corner_of(&face, 0).unwrap_err(), FontError::BadGlyph);
}

#[test]
fn dictionary_operands_come_in_every_encoding() {
    use Cs::{N, Op};
    let locals = [Some(cff_index(&[charstring(&[N(5), N(5), Op(5), Op(11)])]))];
    let select = [0u8, 0, 0, 0, 0, 0, 0];
    let parse = |prefix: &[u8], suffix: &[u8]| {
        Face::parse(cff_cid_font(
            &calling_glyphs(),
            &locals,
            &select,
            prefix,
            suffix,
        ))
    };
    // More operands than the stack holds, and a real number longer than
    // its buffer, are read as far as they fit.
    let mut flood = vec![139u8; 60];
    flood.extend([13]);
    flood.push(30);
    flood.extend([0x00; 30]);
    flood.push(0x2F);
    flood.push(13);
    assert!(parse(&flood, &[]).is_ok());
    // Integers of three widths and a real number, all consumed by an
    // operator this crate does not use.
    let noise = [28, 1, 0, 247, 5, 251, 5, 30, 0x1A, 0x5F, 2];
    assert!(parse(&noise, &[]).is_ok());
    // A real number as the charstring type: 2, 2e0, 2e-0, 2.0 and a
    // reserved nibble that is skipped all mean type 2.
    for real in [
        &[0x2F][..],
        &[0x2B, 0x0F],
        &[0x2C, 0x0F],
        &[0x2A, 0x0F],
        &[0x2D, 0xFF],
    ] {
        let mut suffix = vec![30];
        suffix.extend_from_slice(real);
        suffix.extend([12, 6]);
        assert!(parse(&[], &suffix).is_ok(), "{real:02x?}");
    }
    // Type 1, a negative type, and an unparsable number are not type 2.
    for real in [&[0x1Fu8][..], &[0xE2, 0xFF], &[0xA0, 0xFF]] {
        let mut suffix = vec![30];
        suffix.extend_from_slice(real);
        suffix.extend([12, 6]);
        assert_eq!(
            parse(&[], &suffix).unwrap_err(),
            FontError::Unsupported {
                what: "Type 1 charstrings inside CFF"
            },
            "{real:02x?}"
        );
    }
    let mut suffix = vec![30, 0x2F];
    suffix.extend([12, 6]);
    assert!(parse(&[], &suffix).is_ok());
    // A dictionary that ends inside an operator or an operand is read as far as it goes.
    assert!(parse(&[], &[12]).is_ok());
    assert!(parse(&[], &[30, 0x12]).is_ok());
    assert!(parse(&[], &[28, 1]).is_ok());
    assert!(parse(&[], &[247]).is_ok());
    // An operand the format does not define ends the dictionary.
    assert!(parse(&[], &[22]).is_ok());
}

#[test]
fn subroutine_numbers_are_biased_by_the_size_of_their_index() {
    use Cs::{N, Op};
    let draw = charstring(&[N(10), N(0), Op(5), Op(11)]);
    let filler = charstring(&[Op(11)]);
    let glyph = |bias: i16| charstring(&[N(0), N(0), Op(21), N(bias), Op(10), Op(14)]);
    for (count, bias) in [(1240usize, -1131i16), (33_900, -32768)] {
        let mut subrs = vec![draw.clone()];
        subrs.resize(count, filler.clone());
        let index = cff_index(&subrs);
        let font = cff_font_from(&vec![glyph(bias); 6], &cff_index(&[]), &index);
        let face = Face::parse(font).unwrap();
        let outline = outline_of(&face, 0).unwrap();
        assert_eq!(
            outline.segments[0],
            Segment::Line(Point::new(0.0, 0.0), Point::new(10.0, 0.0)),
            "{count} subroutines"
        );
    }
}

#[test]
fn a_charstring_that_fans_out_through_its_subroutines_is_cut_off() {
    use Cs::{N, Op};
    // Subroutine k calls subroutine k + 1 four times; there are ten.
    let mut subrs = Vec::new();
    for k in 0..9i16 {
        let mut code = Vec::new();
        for _ in 0..4 {
            code.extend([N(k + 1 - 107), Op(10)]);
        }
        code.push(Op(11));
        subrs.push(charstring(&code));
    }
    subrs.push(charstring(&[Op(11)]));
    let glyph = charstring(&[N(0 - 107), Op(10), Op(14)]);
    let font = cff_font_from(&vec![glyph; 6], &cff_index(&[]), &cff_index(&subrs));
    let face = Face::parse(font).unwrap();
    assert_eq!(outline_of(&face, 0).unwrap_err(), FontError::TooComplex);
    assert_eq!(
        outline_of(&face, 6).unwrap_err(),
        FontError::GlyphOutOfRange
    );
    assert_eq!(face.glyph_bounds(GlyphId(60)), None);
}

#[test]
fn flex_curves_and_stack_rolls_follow_their_definitions() {
    use Cs::{N, Op, Raw};
    let run = |code: &[Cs]| {
        let face = Face::parse(cff_font_of(code)).unwrap();
        outline_of(&face, 1)
    };
    let nums = |v: &[i16]| v.iter().map(|&x| N(x)).collect::<Vec<_>>();
    let flex = |op: u8, args: &[i16]| {
        let mut code = nums(args);
        code.extend([Raw(12), Raw(op), Op(14)]);
        code
    };
    let end_of = |code: &[Cs]| run(code).unwrap().segments[1].end();
    // flex: two curves, every operand a relative step.
    assert_eq!(
        end_of(&flex(35, &[10, 0, 10, 0, 10, 0, 10, 0, 10, 0, 10, 0, 50])),
        Point::new(60.0, 0.0)
    );
    // hflex1: the second curve ends where the first began, vertically.
    let outline = run(&flex(36, &[10, 5, 10, 5, 10, 10, 10, -5, 10])).unwrap();
    assert_eq!(outline.segments[1].end(), Point::new(60.0, 0.0));
    // flex1: the last operand is the end on the axis that moved more, and
    // the other coordinate returns to the start.
    assert_eq!(
        end_of(&flex(37, &[10, 1, 10, 1, 10, 1, 10, 1, 10, 1, 7])),
        Point::new(57.0, 0.0)
    );
    assert_eq!(
        end_of(&flex(37, &[1, 10, 1, 10, 1, 10, 1, 10, 1, 10, 7])),
        Point::new(0.0, 57.0)
    );
    // roll: `a b c 3 1 roll` leaves `c a b`; the first of three operands is
    // taken for the width, so the move is by (a, b).
    let rolled = |count: i16, shift: i16| {
        let mut code = nums(&[10, 20, 30, count, shift]);
        code.extend([Raw(12), Raw(30), Op(21), N(1), N(0), Op(5), Op(14)]);
        run(&code)
    };
    assert_eq!(
        rolled(3, 1).unwrap().segments[0],
        Segment::Line(Point::new(10.0, 20.0), Point::new(11.0, 20.0))
    );
    assert_eq!(
        rolled(3, -1).unwrap().segments[0],
        Segment::Line(Point::new(30.0, 10.0), Point::new(31.0, 10.0))
    );
    assert_eq!(
        rolled(0, 5).unwrap().segments[0],
        Segment::Line(Point::new(20.0, 30.0), Point::new(21.0, 30.0)),
        "a roll of nothing leaves the stack alone; the first operand is the width"
    );
    assert_eq!(rolled(9, 1).unwrap_err(), FontError::BadGlyph);
}

// ---------------------------------------------------------------------------
// Layout over a face with ligatures, dashes, an ellipsis and fallbacks.
// ---------------------------------------------------------------------------

/// A format 13 character map: (first, last, glyph) groups, each range
/// mapping to the one glyph.
fn cmap13(groups: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut sub = u16s(&[13, 0]);
    be32(&mut sub, 16 + 12 * groups.len() as u32);
    be32(&mut sub, 0);
    be32(&mut sub, groups.len() as u32);
    for &(a, b, g) in groups {
        be32(&mut sub, a);
        be32(&mut sub, b);
        be32(&mut sub, g);
    }
    cmap_of(&[(3, 10, sub)])
}

/// The test face with glyphs for a space, letters, "-", ".", an em dash and
/// an ellipsis, and a ligature that joins two letters into glyph 3.
fn rich_font(extra: &[(u32, u32, u32)], ligature: bool) -> Vec<u8> {
    let mut groups = vec![
        (0x20, 0x20, 1),
        (0x2D, 0x2E, 5),
        (0x41, 0x43, 2),
        (0x61, 0x7A, 2),
        (0x2014, 0x2014, 5),
        (0x2026, 0x2026, 4),
    ];
    groups.extend_from_slice(extra);
    groups.sort_unstable();
    let mut add = vec![(b"cmap", cmap13(&groups))];
    if ligature {
        let sub = ligature_sub(&coverage1(&[2]), &[vec![(3, vec![2])]]);
        add.push((b"GSUB", liga_table(&[lookup(4, &[sub])])));
    }
    retable(&test_font(), 0x0001_0000, &[b"cmap"], &add)
}

fn rich() -> (FontLibrary, FaceId) {
    let mut fonts = FontLibrary::new();
    let id = fonts.load(rich_font(&[], true)).unwrap();
    (fonts, id)
}

#[test]
fn a_line_may_break_after_an_em_dash_but_not_before_a_following_space() {
    let (fonts, face) = rich();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "bbb\u{2014}bbb";
    layout.layout(
        &fonts,
        text,
        &style,
        &LayoutOptions {
            ligatures: false,
            ..options(30.0)
        },
    );
    assert_eq!(line_texts(&layout, text), ["bbb\u{2014}", "bbb"]);
}

#[test]
fn ligatures_take_one_glyph_for_several_letters_and_carets_stop_inside() {
    let (fonts, face) = rich();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "aaaaa";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    let glyphs = layout.glyphs();
    assert_eq!(glyphs.len(), 3, "two ligatures and a letter");
    assert_eq!(
        (glyphs[0].glyph, glyphs[0].chars, glyphs[0].byte_len),
        (GlyphId(3), 2, 2)
    );
    assert_eq!((glyphs[1].byte_start, glyphs[2].glyph), (2, GlyphId(2)));
    assert_eq!(layout.width(), 18.0);
    // A click on either half of a ligature lands on the stop of that letter.
    assert_eq!(layout.hit_test(1.0, 5.0).index, 0);
    assert_eq!(layout.hit_test(4.0, 5.0).index, 1);
    assert_eq!(layout.hit_test(7.0, 5.0).index, 2);
    assert_eq!(layout.hit_test(100.0, 5.0).index, 5);

    // Switched off, or with letters spaced apart, there are no ligatures.
    layout.layout(
        &fonts,
        text,
        &style,
        &LayoutOptions {
            ligatures: false,
            ..options(f32::INFINITY)
        },
    );
    assert_eq!(layout.glyphs().len(), 5);
    let spaced = TextStyle {
        letter_spacing: 1.0,
        ..style
    };
    layout.layout(&fonts, text, &spaced, &options(f32::INFINITY));
    assert_eq!(layout.glyphs().len(), 5);
    // A ligature's first letter followed by something else stays a letter.
    layout.layout(&fonts, "a b", &style, &options(f32::INFINITY));
    assert_eq!(layout.glyphs().len(), 3);
}

#[test]
fn characters_the_face_lacks_are_drawn_by_a_fallback_face_at_its_own_scale() {
    let mut fonts = FontLibrary::new();
    let main = fonts.load(rich_font(&[], false)).unwrap();
    let other = fonts.load(rich_font(&[(0x58, 0x58, 1)], false)).unwrap();
    fonts.set_fallbacks(main, &[other]);
    let mut layout = TextLayout::new();
    layout.layout(
        &fonts,
        "aXa",
        &TextStyle::new(main, 10.0),
        &options(f32::INFINITY),
    );
    let g = layout.glyphs();
    assert_eq!((g[0].face, g[1].face, g[2].face), (main, other, main));
    assert_eq!(g[1].glyph, GlyphId(1));
    assert_eq!(g[1].advance, 3.0, "the fallback's own advance for a space");
}

#[test]
fn a_face_with_an_ellipsis_cuts_with_one_glyph_and_drops_a_cut_mark_with_its_letter() {
    let (fonts, face) = rich();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let label = LayoutOptions {
        wrap: Wrap::None,
        overflow: Overflow::Ellipsis,
        ligatures: false,
        ..options(30.0)
    };
    // The accent has no glyph here; it rides on the letter before it.
    let text = "bbbbb\u{0301}";
    layout.layout(&fonts, text, &style, &label);
    assert!(layout.truncated());
    let ellipsis: Vec<_> = layout
        .glyphs()
        .iter()
        .filter(|g| g.kind == GlyphKind::Ellipsis)
        .collect();
    assert_eq!(ellipsis.len(), 1, "a single '\u{2026}'");
    assert_eq!(ellipsis[0].glyph, GlyphId(4));
    assert!(layout.width() <= 30.0);
    // A cut that lands on a letter and its mark keeps neither.
    let kept: Vec<_> = layout
        .glyphs()
        .iter()
        .filter(|g| g.kind == GlyphKind::Glyph)
        .map(|g| g.byte_start)
        .collect();
    assert_eq!(kept, [0, 1, 2, 3]);
}

#[test]
fn vertical_alignment_decoration_snapping_and_selections_follow_the_box() {
    let (fonts, face) = rich();
    let style = TextStyle::new(face, 10.0)
        .underline(true)
        .strikethrough(true);
    let mut layout = TextLayout::new();
    let boxed = |v| LayoutOptions {
        max_height: 50.0,
        vertical_align: v,
        ..options(f32::INFINITY)
    };
    layout.layout(&fonts, "bbb", &style, &boxed(VerticalAlign::Top));
    let top = layout.lines()[0].baseline;
    layout.layout(&fonts, "bbb", &style, &boxed(VerticalAlign::Middle));
    assert_eq!(layout.lines()[0].baseline, top + 20.0);
    layout.layout(&fonts, "bbb", &style, &boxed(VerticalAlign::Bottom));
    assert_eq!(layout.lines()[0].baseline, top + 40.0);

    // On whole pixels the bars have whole thicknesses and positions.
    layout.layout(
        &fonts,
        "bbb",
        &style,
        &LayoutOptions {
            snap_to_pixels: true,
            ..options(f32::INFINITY)
        },
    );
    assert_eq!(layout.decorations().len(), 2);
    for bar in layout.decorations() {
        assert_eq!(bar.y, bar.y.round(), "{bar:?}");
        assert_eq!(bar.height, bar.height.round());
        assert!(bar.height >= 1.0);
    }

    // A selection that ends where a line begins does not reach that line.
    let text = "bb\nbb";
    layout.layout(&fonts, text, &style, &options(f32::INFINITY));
    let mut rects = Vec::new();
    layout.selection_rects(1..3, &mut rects);
    assert_eq!(rects.len(), 1);
    assert_eq!(rects[0].x, 3.0, "halfway through the ligature");
    rects.clear();
    layout.selection_rects(0..text.len(), &mut rects);
    assert_eq!(rects.len(), 2);
    rects.clear();
    layout.selection_rects(std::ops::Range { start: 4, end: 2 }, &mut rects);
    assert_eq!(
        rects.len(),
        2,
        "a reversed range is the same range: the line feed and a letter"
    );
}

#[test]
fn a_layout_that_was_never_run_answers_every_question_with_the_start() {
    let layout = TextLayout::new();
    assert_eq!(layout.caret(0), Caret::default());
    assert_eq!(layout.hit_test(5.0, 5.0), CaretPosition::default());
    assert_eq!(layout.line_end(0), CaretPosition::default());
    assert_eq!(layout.line_start(0), CaretPosition::default());
    assert_eq!(layout.caret_up(0, None), CaretPosition::default());
    assert_eq!(layout.caret_down(0, None), CaretPosition::default());
    let mut rects = Vec::new();
    layout.selection_rects(0..4, &mut rects);
    assert_eq!(rects, []);
}

#[test]
fn a_soft_hyphen_in_a_face_without_a_hyphen_shows_nothing_at_a_break() {
    let mut fonts = FontLibrary::new();
    let sub = trimmed(0x61, &[2, 2, 2]);
    let face = fonts.load(font_with_cmap(1, &sub)).unwrap();
    let style = TextStyle::new(face, 10.0);
    let mut layout = TextLayout::new();
    let text = "aa\u{00AD}aa";
    layout.layout(&fonts, text, &style, &options(14.0));
    assert_eq!(layout.lines().len(), 2);
    assert!(
        layout
            .glyphs()
            .iter()
            .all(|g| g.kind != GlyphKind::Glyph || g.byte_len == 1),
        "no hyphen glyph was added"
    );
}

// ---------------------------------------------------------------------------
// Rasteriser budgets and degenerate geometry.
// ---------------------------------------------------------------------------

#[test]
fn outlines_with_more_lines_than_any_glyph_are_refused_by_both_fields() {
    // A zigzag of 210000 short edges inside a 100 by 100 box.
    let mut outline = Outline::new();
    outline.move_to(Point::new(0.0, 0.0));
    for i in 1..210_000 {
        let x = (i % 100) as f32;
        let y = if i % 2 == 0 { 0.0 } else { 100.0 };
        outline.line_to(Point::new(x, y));
    }
    outline.close();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.distance_field(&outline, 1.0, 4.0, &mut bitmap);
    assert!(bitmap.is_empty() && bitmap.data.is_empty());
    raster.multi_channel_distance_field(&outline, 1.0, 4.0, &mut bitmap);
    assert!(bitmap.is_empty() && bitmap.data.is_empty());
}

#[test]
fn a_fill_that_costs_more_than_the_budget_is_refused_by_both_fields() {
    // 25000 edges each crossing 900 rows: 22 million row visits just to
    // find which texels are inside, before any distance is measured.
    let mut outline = Outline::new();
    outline.move_to(Point::new(0.0, 0.0));
    for i in 0..25_000 {
        outline.line_to(Point::new(1.0 + (i % 50) as f32, 900.0));
        outline.line_to(Point::new(0.0, 0.0));
    }
    outline.close();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.distance_field(&outline, 1.0, 1.0, &mut bitmap);
    assert!(bitmap.is_empty());
    raster.multi_channel_distance_field(&outline, 1.0, 1.0, &mut bitmap);
    assert!(bitmap.is_empty());
}

#[test]
fn a_degenerate_segment_at_a_corner_does_not_break_the_multi_channel_field() {
    // A square whose corner carries a zero-length line and a cubic whose
    // control points all coincide: neither has a direction.
    let p = Point::new;
    let mut outline = Outline::new();
    outline.move_to(p(0.0, 0.0));
    outline.line_to(p(0.0, 10.0));
    outline.line_to(p(0.0, 10.0));
    outline.cubic_to(p(0.0, 10.0), p(0.0, 10.0), p(0.0, 10.0));
    outline.line_to(p(10.0, 10.0));
    outline.line_to(p(10.0, 0.0));
    outline.close();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.multi_channel_distance_field(&outline, 1.0, 3.0, &mut bitmap);
    assert!(!bitmap.is_empty());
    assert_eq!(
        bitmap.data.len(),
        (bitmap.width * bitmap.height * 3) as usize
    );
    // The middle of the square is inside in every channel.
    let (w, h) = (bitmap.width as usize, bitmap.height as usize);
    let at = ((h / 2) * w + w / 2) * 3;
    assert!(bitmap.data[at..at + 3].iter().all(|&v| v > 200));
    assert!(bitmap.data[..3].iter().all(|&v| v < 60), "far outside");
}

#[test]
fn a_teardrop_with_one_corner_gets_three_colours_along_its_edge() {
    let p = Point::new;
    let mut outline = Outline::new();
    outline.move_to(p(0.0, 0.0));
    outline.cubic_to(p(40.0, 5.0), p(40.0, 35.0), p(0.0, 40.0));
    outline.cubic_to(p(-40.0, 45.0), p(-20.0, 10.0), p(0.0, 0.0));
    outline.close();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.multi_channel_distance_field(&outline, 1.0, 4.0, &mut bitmap);
    assert!(!bitmap.is_empty());
    // Away from the tip the channels agree on inside and outside.
    let (w, h) = (bitmap.width as usize, bitmap.height as usize);
    let centre = ((h / 2) * w + w * 6 / 10) * 3;
    assert!(bitmap.data[centre..centre + 3].iter().all(|&v| v > 160));
}

#[test]
fn the_atlas_and_its_hasher_describe_themselves() {
    let atlas = GlyphAtlas::new(AtlasConfig::default());
    let text = format!("{atlas:?}");
    assert!(
        text.starts_with("GlyphAtlas") && text.contains("width: 1024"),
        "{text}"
    );
    assert!(text.contains("glyphs: 0"), "{text}");
    assert_eq!(AtlasConfig::default(), AtlasConfig::coverage(1024, 1024));
}

#[test]
fn a_glyph_too_expensive_to_draw_is_remembered_as_empty_and_leaves_its_room() {
    // 30000 edges across 1000 font units of height: at 100 px per em each
    // crosses a hundred rows, past what the coverage rasteriser will do.
    let zigzag: Vec<(i16, i16, bool)> = (0..30_000)
        .map(|i| ((i % 500) as i16, if i % 2 == 0 { 0 } else { 1000 }, true))
        .collect();
    let font = Face::parse(test_font_long(&[
        simple_glyph(&[&zigzag]),
        simple_glyph(&[SQUARE]),
    ]))
    .unwrap();
    let mut fonts = FontLibrary::new();
    let face = fonts.add(font);
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(256, 256));
    let key = |glyph: u16| GlyphKey {
        face,
        glyph: GlyphId(glyph),
        size: 100.0,
        subpixel_x: 0.0,
    };
    assert_eq!(atlas.glyph(&fonts, key(0)), None);
    assert_eq!(atlas.glyph(&fonts, key(0)), None, "still nothing, quickly");
    let square = atlas.glyph(&fonts, key(1)).unwrap();
    assert_eq!(
        square.rect.x, 1,
        "the failed glyph took no room: padding only"
    );
}

#[test]
fn slots_freed_in_a_busy_atlas_are_split_for_narrower_glyphs() {
    let (fonts, face) = library();
    let mut noise = Noise(0x1234_5678_9ABC_DEF1);
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(160, 80));
    for _ in 0..600 {
        atlas.begin_frame();
        let mut live: Vec<AtlasRect> = Vec::new();
        for _ in 0..4 {
            let size = 6.0 + noise.below(40) as f32;
            let key = GlyphKey {
                face,
                glyph: GlyphId(2 + noise.below(2) as u16),
                size,
                subpixel_x: 0.0,
            };
            if let Some(g) = atlas.glyph(&fonts, key) {
                for other in live.iter().filter(|o| **o != g.rect) {
                    let apart = g.rect.x + g.rect.width <= other.x
                        || other.x + other.width <= g.rect.x
                        || g.rect.y + g.rect.height <= other.y
                        || other.y + other.height <= g.rect.y;
                    assert!(apart, "{:?} overlaps {other:?}", g.rect);
                }
                live.push(g.rect);
            }
        }
    }
}

/// Sixty bars, each 1000 by 4 pixels, one above the other: a boundary
/// of well over a hundred thousand pixels inside a 1000 by 960 box.
fn comb(width: f32, pitch: f32) -> Outline {
    let mut outline = Outline::new();
    for k in 0..60 {
        let y = k as f32 * pitch;
        rect(&mut outline, 0.0, y, width, y + 4.0, true);
    }
    outline
}

#[test]
fn a_boundary_too_long_to_check_falls_back_to_the_plain_distance_in_every_channel() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.multi_channel_distance_field(&comb(1000.0, 16.0), 1.0, 4.0, &mut bitmap);
    assert!(!bitmap.is_empty());
    assert_eq!(
        bitmap.data.len(),
        (bitmap.width * bitmap.height * 3) as usize
    );
    assert!(
        bitmap
            .data
            .as_chunks::<3>()
            .0
            .iter()
            .all(|t| t[0] == t[1] && t[1] == t[2]),
        "a rounded-corner field: all three channels are the plain distance"
    );
    let (w, h) = (bitmap.width as usize, bitmap.height as usize);
    let bar = ((4 + 2) * w + w / 2) * 3;
    assert!(
        bitmap.data[bar] > 150,
        "inside a bar: {} ({}x{})",
        bitmap.data[bar],
        w,
        h
    );
    assert!(
        bitmap.data[((10 + 4) * w + w / 2) * 3] < 100,
        "between bars"
    );
}

#[test]
fn a_very_wide_spread_over_a_long_boundary_is_answered_within_the_budget() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    raster.multi_channel_distance_field(&comb(800.0, 12.0), 1.0, 64.0, &mut bitmap);
    let channels = if bitmap.is_empty() { 0 } else { 3 };
    assert_eq!(
        bitmap.data.len(),
        (bitmap.width * bitmap.height) as usize * channels
    );
}

#[test]
fn a_font_dictionary_map_that_leaves_a_glyph_unlisted_means_dictionary_zero() {
    use Cs::{N, Op};
    let locals = [Some(cff_index(&[charstring(&[
        N(700),
        N(500),
        N(-700),
        Op(7),
        Op(11),
    ])]))];
    // One range, glyphs 0 and 1 only.
    let mut ranges = vec![3u8];
    be16(&mut ranges, 1);
    be16(&mut ranges, 0);
    ranges.push(0);
    be16(&mut ranges, 2);
    let face = Face::parse(cff_cid_font(&calling_glyphs(), &locals, &ranges, &[], &[])).unwrap();
    assert_eq!(corner_of(&face, 1), Ok((500.0, 700.0)));
    assert_eq!(
        corner_of(&face, 4),
        Ok((500.0, 700.0)),
        "unlisted: dictionary 0"
    );
}

#[test]
fn a_pair_table_whose_coverage_lies_outside_the_file_marks_nothing() {
    let mut sub = pair_format1(&coverage1(&[2]), &[vec![(3, vec![-9])]], 0x0004);
    sub[2..4].copy_from_slice(&0xFFF0u16.to_be_bytes());
    let face = with_tables(
        &[b"kern"],
        &[(b"GPOS", kern_feature_table(&[lookup(2, &[sub])]))],
    );
    assert!((0..100).all(|g| !face.layout.kerns(g)));
    assert_eq!(kerning_of(&face, 2, 3), 0.0);
}

#[test]
fn a_character_map_subtable_at_the_last_byte_of_the_file_is_passed_over() {
    let mut file = test_font();
    let at = file.len();
    // The directory's cmap record now points at 12 bytes at the very end;
    // its only subtable starts on the last byte, where no format fits.
    file.extend(u16s(&[0, 1, 3, 1]));
    be32(&mut file, 11);
    let count = usize::from(u16::from_be_bytes([file[4], file[5]]));
    let record = (0..count)
        .map(|i| 12 + i * 16)
        .find(|&r| &file[r..r + 4] == b"cmap")
        .unwrap();
    file[record + 8..record + 12].copy_from_slice(&(at as u32).to_be_bytes());
    file[record + 12..record + 16].copy_from_slice(&12u32.to_be_bytes());
    let face = Face::parse(file).unwrap();
    assert_eq!(face.glyph('A'), None);
}

#[test]
fn a_composite_of_more_components_than_the_budget_is_refused() {
    let square = 0u16;
    let part = |more: bool| {
        component(
            0x0001 | 0x0002 | if more { 0x0020 } else { 0 },
            square,
            &[0; 4],
        )
    };
    let mut parts = vec![part(true); 511];
    parts.push(part(false));
    let fits = composite_of(&parts);
    parts.pop();
    parts.push(part(true));
    parts.push(part(false));
    let over = composite_of(&parts);
    let face = Face::parse(test_font_long(&[simple_glyph(&[SQUARE]), fits, over])).unwrap();
    assert_eq!(outline_of(&face, 1).unwrap().contour_ends.len(), 512);
    assert_eq!(outline_of(&face, 2).unwrap_err(), FontError::TooComplex);
}

#[test]
fn a_slot_freed_beside_a_live_glyph_is_shared_by_narrower_glyphs() {
    // Two wide bars and narrow ones of the same height: at 100 px per em,
    // 40 by 20 texels and 10 by 20.
    let wide: &[(i16, i16, bool)] = &[
        (0, 0, true),
        (0, 200, true),
        (400, 200, true),
        (400, 0, true),
    ];
    let narrow: &[(i16, i16, bool)] = &[
        (0, 0, true),
        (0, 200, true),
        (100, 200, true),
        (100, 0, true),
    ];
    let glyphs: Vec<Vec<u8>> = [wide, wide]
        .into_iter()
        .chain(std::iter::repeat_n(narrow, 12))
        .map(|c| simple_glyph(&[c]))
        .collect();
    let mut fonts = FontLibrary::new();
    let face = fonts.add(Face::parse(test_font_with(&glyphs)).unwrap());
    let key = |glyph: u16| GlyphKey {
        face,
        glyph: GlyphId(glyph),
        size: 100.0,
        subpixel_x: 0.0,
    };
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(100, 40));
    atlas.begin_frame();
    let mut placed = Vec::new();
    for glyph in 0..12 {
        placed.push(atlas.glyph(&fonts, key(glyph)));
    }
    // Next frame only one narrow glyph is still wanted; making room for a
    // new one frees the wide bars beside it, and the new narrow glyph
    // takes a part of the first freed slot.
    atlas.begin_frame();
    let kept = atlas.glyph(&fonts, key(2));
    let fresh = atlas.glyph(&fonts, key(12));
    let after = atlas.glyph(&fonts, key(13));
    let (kept, fresh, after) = (kept.unwrap(), fresh.unwrap(), after.unwrap());
    assert!(
        placed[2].is_some_and(|p| p.rect == kept.rect),
        "kept in place"
    );
    for (a, b) in [(kept, fresh), (kept, after), (fresh, after)] {
        let apart = a.rect.x + a.rect.width <= b.rect.x
            || b.rect.x + b.rect.width <= a.rect.x
            || a.rect.y + a.rect.height <= b.rect.y
            || b.rect.y + b.rect.height <= a.rect.y;
        assert!(apart, "{:?} overlaps {:?}", a.rect, b.rect);
    }
}

#[test]
fn quads_are_rebuilt_when_the_atlas_grows_while_they_are_made() {
    let (fonts, face) = library();
    // One letter in each of thirty sizes: thirty different glyph images.
    let runs: Vec<TextRun> = (0..30)
        .map(|k| TextRun {
            text: "a",
            style: TextStyle::new(face, 12.0 + k as f32),
        })
        .collect();
    let mut layout = TextLayout::new();
    layout.layout_runs(&fonts, &runs, &options(150.0));
    let mut atlas = GlyphAtlas::new(AtlasConfig {
        max_height: 512,
        ..AtlasConfig::coverage(64, 32)
    });
    let mut quads = Vec::new();
    layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
    assert!(atlas.size_generation() > 0, "the atlas had to grow");
    let visible = layout
        .glyphs()
        .iter()
        .filter(|g| g.kind == GlyphKind::Glyph)
        .count();
    assert_eq!(
        quads.len(),
        visible,
        "one quad per glyph, none lost to the growth"
    );
    // Every quad's texture coordinates are inside the atlas as it ended up.
    assert!(quads.iter().all(|q| q.v1 <= 1.0 && q.u1 <= 1.0));
}
