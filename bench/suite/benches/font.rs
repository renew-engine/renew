//! Font timings: laying out a 2,000-character paragraph, rasterising
//! one glyph at 32 px, and building a 48 px signed distance field.
//!
//! The repository ships no font file, so this bench reads the face
//! named by the environment variable `RENEW_BENCH_FONT` (a `.ttf` or
//! `.otf`) and measures nothing when it is unset. Results depend on the
//! face, so a reported number always names the one it was measured
//! with.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use renew_font::{
    FontLibrary, GlyphBitmap, LayoutOptions, Outline, Rasterizer, TextLayout, TextStyle,
};

const PARAGRAPH: &str = "A deterministic simulation gives the same result from the same inputs on \
every machine it runs on. The frame loop is handed its clock, the arithmetic is fixed point, \
randomness is seeded, and every container iterates in a defined order. ";

fn font(c: &mut Criterion) {
    let Some(path) = std::env::var_os("RENEW_BENCH_FONT") else {
        return;
    };
    #[allow(
        clippy::disallowed_methods,
        reason = "a bench reading the font file it was pointed at"
    )]
    let bytes = std::fs::read(&path);
    assert!(bytes.is_ok(), "RENEW_BENCH_FONT must name a readable file");
    let Ok(bytes) = bytes else {
        return;
    };
    let mut fonts = FontLibrary::new();
    let face_id = fonts.load(bytes);
    assert!(
        face_id.is_ok(),
        "RENEW_BENCH_FONT must name a font the engine parses"
    );
    let Ok(face_id) = face_id else {
        return;
    };

    let text: String = PARAGRAPH
        .repeat(2000 / PARAGRAPH.len() + 1)
        .chars()
        .take(2000)
        .collect();
    let style = TextStyle::new(face_id, 18.0);
    let options = LayoutOptions {
        max_width: 640.0,
        ..LayoutOptions::default()
    };
    let mut layout = TextLayout::new();
    c.bench_function("font_layout_2000_chars", |b| {
        b.iter(|| layout.layout(&fonts, black_box(&text), &style, &options));
    });

    let Some(face) = fonts.face(face_id) else {
        return;
    };
    let glyph = face.glyph('g');
    assert!(glyph.is_some(), "the face must have a glyph for 'g'");
    let Some(glyph) = glyph else {
        return;
    };
    let mut outline = Outline::new();
    assert!(
        face.outline(glyph, &mut outline).is_ok(),
        "the outline must read"
    );
    let mut rasterizer = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let scale_32 = face.scale(32.0);
    c.bench_function("font_rasterize_glyph_32px", |b| {
        b.iter(|| rasterizer.rasterize(black_box(&outline), scale_32, 0.25, 0.0, &mut bitmap));
    });
    let scale_48 = face.scale(48.0);
    c.bench_function("font_sdf_glyph_48px_spread_6", |b| {
        b.iter(|| rasterizer.distance_field(black_box(&outline), scale_48, 6.0, &mut bitmap));
    });
}

criterion_group!(benches, font);
criterion_main!(benches);
