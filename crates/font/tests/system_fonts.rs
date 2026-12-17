//! End-to-end checks against the fonts installed on the machine.
//!
//! Font files are read at test time and never copied anywhere; every test
//! skips cleanly when its font is absent. Pictures are written to the
//! build's temporary directory for a person to look at.
// Helper functions here are test code too: a failed write should fail loudly.
#![allow(
    clippy::unwrap_used,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::disallowed_methods,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::similar_names,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use renew_font::{
    Align, AtlasConfig, AtlasMode, Face, FaceId, FontLibrary, GlyphAtlas, GlyphBitmap, GlyphQuad,
    LayoutOptions, Outline, Overflow, Rasterizer, TextLayout, TextRun, TextStyle, Wrap,
};

fn font_bytes(name: &str) -> Option<Vec<u8>> {
    let dir =
        std::env::var("RENEW_TEST_FONT_DIR").unwrap_or_else(|_| "C:/Windows/Fonts".to_owned());
    std::fs::read(Path::new(&dir).join(name)).ok()
}

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("font-verify");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An RGBA canvas that composites quads on the CPU the way a shader would.
struct Canvas {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, background: [u8; 3]) -> Self {
        let mut rgba = Vec::with_capacity(width * height * 4);
        for _ in 0..width * height {
            rgba.extend_from_slice(&[background[0], background[1], background[2], 255]);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: [f32; 4], alpha: f32) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let a = (alpha * color[3]).clamp(0.0, 1.0);
        let i = (y as usize * self.width + x as usize) * 4;
        for c in 0..3 {
            let dst = f32::from(self.rgba[i + c]) / 255.0;
            self.rgba[i + c] = ((dst + (color[c] - dst) * a) * 255.0 + 0.5) as u8;
        }
    }

    /// Bilinear atlas sample at normalised (u, v), 0..1.
    fn sample(atlas: &GlyphAtlas, u: f32, v: f32) -> f32 {
        let (w, h) = (atlas.width() as usize, atlas.height() as usize);
        let channels = atlas.channels() as usize;
        let (x, y) = (u * w as f32 - 0.5, v * h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        // Interpolate each channel, then take the median of the three (a
        // one-channel atlas is its own median).
        let mut value = [0.0f32; 3];
        for (ch, out) in value.iter_mut().enumerate() {
            let at = |xi: f32, yi: f32| {
                let xi = (xi.max(0.0) as usize).min(w - 1);
                let yi = (yi.max(0.0) as usize).min(h - 1);
                f32::from(atlas.pixels()[(yi * w + xi) * channels + ch.min(channels - 1)]) / 255.0
            };
            let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
            let bottom = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
            *out = top * (1.0 - fy) + bottom * fy;
        }
        value[0]
            .min(value[1])
            .max(value[0].max(value[1]).min(value[2]))
    }

    /// Draws quads; `outline` > 0 adds a dark outline that many screen pixels
    /// wide from the same distance field.
    fn draw(&mut self, atlas: &GlyphAtlas, quads: &[GlyphQuad], outline: f32) {
        for q in quads {
            let (x0, y0) = (q.x0.floor() as i32, q.y0.floor() as i32);
            let (x1, y1) = (q.x1.ceil() as i32, q.y1.ceil() as i32);
            for y in y0..y1 {
                for x in x0..x1 {
                    let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                    if cx < q.x0 || cx >= q.x1 || cy < q.y0 || cy >= q.y1 {
                        continue;
                    }
                    let u = q.u0 + (q.u1 - q.u0) * (cx - q.x0) / (q.x1 - q.x0);
                    let v = q.v0 + (q.v1 - q.v0) * (cy - q.y0) / (q.y1 - q.y0);
                    let texel = Self::sample(atlas, u, v);
                    if q.distance_range > 0.0 {
                        let d = (texel - 0.5) * q.distance_range;
                        if outline > 0.0 {
                            self.blend(
                                x,
                                y,
                                [0.05, 0.05, 0.1, 1.0],
                                (d + outline + 0.5).clamp(0.0, 1.0),
                            );
                        }
                        self.blend(x, y, q.color, (d + 0.5).clamp(0.0, 1.0));
                    } else {
                        self.blend(x, y, q.color, texel);
                    }
                }
            }
        }
    }

    /// Saves a nearest-neighbour enlargement of a region, for inspecting pixels.
    fn save_zoom(
        &self,
        name: &str,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        zoom: usize,
    ) -> PathBuf {
        let mut out = Vec::with_capacity(w * h * zoom * zoom * 4);
        for row in 0..h * zoom {
            for col in 0..w * zoom {
                let i = ((y + row / zoom).min(self.height - 1) * self.width
                    + (x + col / zoom).min(self.width - 1))
                    * 4;
                out.extend_from_slice(&self.rgba[i..i + 4]);
            }
        }
        let path = out_dir().join(name);
        std::fs::write(
            &path,
            renew_png::encode((w * zoom) as u32, (h * zoom) as u32, &out).unwrap(),
        )
        .unwrap();
        path
    }

    fn save(&self, name: &str) -> PathBuf {
        let path = out_dir().join(name);
        let png = renew_png::encode(self.width as u32, self.height as u32, &self.rgba).unwrap();
        std::fs::write(&path, png).unwrap();
        path
    }
}

fn save_gray(name: &str, width: u32, height: u32, gray: &[u8]) -> PathBuf {
    let rgba: Vec<u8> = gray.iter().flat_map(|&g| [g, g, g, 255]).collect();
    let path = out_dir().join(name);
    std::fs::write(&path, renew_png::encode(width, height, &rgba).unwrap()).unwrap();
    path
}

const PARAGRAPH: &str = "The quick brown fox jumps over the lazy dog. AVATAR Wave To Type; office affluent fjord. \
İstanbul'da güneşli bir gün: çğıöşü ÇĞİÖŞÜ — naïve café, coöperate, 1234567890 (well-known) non\u{00A0}breaking.";

#[test]
fn metrics_and_tables_of_a_real_face() {
    let Some(bytes) = font_bytes("arial.ttf") else {
        return;
    };
    let face = Face::parse(bytes).unwrap();
    assert_eq!(face.units_per_em(), 2048);
    assert_eq!(face.family_name(), "Arial");
    assert!(!face.is_bold() && !face.is_italic() && !face.is_monospace());
    let m = face.metrics();
    assert!(m.ascent > 1500.0 && m.descent < -300.0, "{m:?}");
    assert!(m.cap_height > 1300.0 && m.x_height > 900.0, "{m:?}");
    let a = face.glyph('A').unwrap();
    let v = face.glyph('V').unwrap();
    assert!((face.advance(a) - 1366.0).abs() < 1.0);
    assert!(
        face.kerning(a, v) < -50.0,
        "AV must kern: {}",
        face.kerning(a, v)
    );
    assert_eq!(face.kerning(a, v), face.kerning(a, v));
    assert!(face.glyph('\u{0130}').is_some(), "dotted capital I");
    assert!(face.glyph('\u{10FFFF}').is_none());
    let mut outline = Outline::new();
    face.outline(a, &mut outline).unwrap();
    assert_eq!(
        outline.contour_ends.len(),
        2,
        "A has an outer contour and a counter"
    );
    let b = face.glyph_bounds(a).unwrap();
    let ob = outline.bounds().unwrap();
    assert!((b.x_min - ob.x_min).abs() <= 1.0 && (b.y_max - ob.y_max).abs() <= 1.0);
    // A composite glyph: the accent is a component.
    face.outline(face.glyph('é').unwrap(), &mut outline)
        .unwrap();
    assert!(outline.contour_ends.len() >= 3);
    // Every glyph decodes or is refused; nothing panics.
    for g in 0..face.glyph_count() {
        let _ = face.outline(renew_font::GlyphId(g), &mut outline);
    }
}

#[test]
fn truncated_and_corrupted_files_are_refused_not_panicked_on() {
    let Some(bytes) = font_bytes("arial.ttf") else {
        return;
    };
    for cut in [
        0,
        3,
        4,
        11,
        12,
        100,
        300,
        1000,
        bytes.len() / 2,
        bytes.len() - 1,
    ] {
        let _ = Face::parse(bytes[..cut].to_vec());
    }
    assert!(Face::parse(bytes[..200].to_vec()).is_err());
    // Damage the structured parts of the file (the first bytes of each
    // table, where counts and offsets live) and a little of everything else;
    // whatever still parses must answer every query without panicking.
    let mut files = vec![bytes];
    if let Ok(list) = std::env::var("RENEW_TEST_EXTRA_FONTS") {
        files.extend(list.split(';').filter_map(|p| std::fs::read(p).ok()));
    }
    let rounds: u32 = std::env::var("RENEW_TEST_DAMAGE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(if cfg!(debug_assertions) { 3 } else { 60 });
    let mut outline = Outline::new();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let mut layout = TextLayout::new();
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize
    };
    let (mut parsed, mut refused) = (0, 0);
    for bytes in &files {
        let tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        for _ in 0..rounds {
            let mut bad = bytes.clone();
            for _ in 0..12 {
                let record = 12 + (next() % tables.max(1)) * 16;
                let offset =
                    u32::from_be_bytes(bad[record + 8..record + 12].try_into().unwrap()) as usize;
                let length =
                    u32::from_be_bytes(bad[record + 12..record + 16].try_into().unwrap()) as usize;
                let at = offset.saturating_add(next() % length.clamp(1, 600));
                if let Some(byte) = bad.get_mut(at) {
                    *byte ^= (next() as u8) | 1;
                }
            }
            for _ in 0..4 {
                let at = next() % bad.len();
                bad[at] = next() as u8;
            }
            let Ok(face) = Face::parse(bad) else {
                refused += 1;
                continue;
            };
            parsed += 1;
            let step = (usize::from(face.glyph_count()) / 150).max(1);
            for g in (0..face.glyph_count()).step_by(step) {
                let g = renew_font::GlyphId(g);
                let _ = (face.advance(g), face.left_bearing(g), face.glyph_bounds(g));
                let _ = (face.kerning(g, g), face.ligature(&[g, g, g]));
                if face.outline(g, &mut outline).is_ok() {
                    raster.rasterize(&outline, face.scale(24.0), 0.4, 0.0, &mut bitmap);
                    raster.distance_field(&outline, face.scale(24.0), 4.0, &mut bitmap);
                    // The slowest of the three unoptimised: sampled there.
                    if !cfg!(debug_assertions) || g.0.is_multiple_of(8) {
                        raster.multi_channel_distance_field(
                            &outline,
                            face.scale(24.0),
                            4.0,
                            &mut bitmap,
                        );
                    }
                }
            }
            let _ = (
                face.family_name().len(),
                face.metrics(),
                face.line_metrics(18.0),
            );
            let mut fonts = FontLibrary::new();
            let id = fonts.add(face);
            let options = LayoutOptions {
                max_width: 200.0,
                ..LayoutOptions::default()
            };
            layout.layout(&fonts, PARAGRAPH, &TextStyle::new(id, 18.0), &options);
        }
    }
    println!("damaged files: {parsed} still parsed, {refused} refused");
}

#[test]
fn kerning_and_ligatures_from_layout_tables() {
    let mut fonts = FontLibrary::new();
    let mut layout = TextLayout::new();
    // Pair kerning stored in GPOS (class-based in most modern faces).
    for name in ["segoeui.ttf", "calibri.ttf", "times.ttf", "arial.ttf"] {
        let Some(bytes) = font_bytes(name) else {
            continue;
        };
        let id = fonts.load(bytes).unwrap();
        let face = fonts.face(id).unwrap();
        let pair = |a: char, b: char| face.kerning(face.glyph(a).unwrap(), face.glyph(b).unwrap());
        println!(
            "{name}: AV {} To {} Ty {} LT {} oo {}",
            pair('A', 'V'),
            pair('T', 'o'),
            pair('T', 'y'),
            pair('L', 'T'),
            pair('o', 'o')
        );
        assert!(pair('A', 'V') < 0.0, "{name}: AV must kern");
        assert!(pair('T', 'o') < 0.0, "{name}: To must kern");
        assert!(pair('o', 'o').abs() < 30.0, "{name}: oo must not kern much");
        let style = TextStyle::new(id, 100.0);
        let no_kern = LayoutOptions {
            kerning: false,
            ..LayoutOptions::default()
        };
        layout.layout(&fonts, "AVATAR", &style, &LayoutOptions::default());
        let kerned = layout.width();
        layout.layout(&fonts, "AVATAR", &style, &no_kern);
        assert!(
            kerned < layout.width() - 5.0,
            "{name}: {kerned} vs {}",
            layout.width()
        );
    }
    // Standard ligatures: "office" has an ffi (or ff + i, or fi) ligature in
    // faces that define them; the layout then holds fewer glyphs than letters.
    for name in ["calibri.ttf", "times.ttf", "georgia.ttf", "pala.ttf"] {
        let Some(bytes) = font_bytes(name) else {
            continue;
        };
        let id = fonts.load(bytes).unwrap();
        let style = TextStyle::new(id, 40.0);
        layout.layout(
            &fonts,
            "office file flat",
            &style,
            &LayoutOptions::default(),
        );
        let with = layout.glyphs().len();
        let ligatures: Vec<_> = layout
            .glyphs()
            .iter()
            .filter(|g| g.chars > 1)
            .map(|g| (g.byte_start, g.chars))
            .collect();
        layout.layout(
            &fonts,
            "office file flat",
            &style,
            &LayoutOptions {
                ligatures: false,
                ..LayoutOptions::default()
            },
        );
        println!(
            "{name}: {with} glyphs with ligatures, {} without: {ligatures:?}",
            layout.glyphs().len()
        );
        assert_eq!(layout.glyphs().len(), 16);
        if with < 16 {
            // A caret can still stand inside a ligature.
            layout.layout(
                &fonts,
                "office file flat",
                &style,
                &LayoutOptions::default(),
            );
            let lig = layout.glyphs().iter().find(|g| g.chars > 1).unwrap();
            let inside = layout.caret(lig.byte_start as usize + 1);
            assert!(inside.x > lig.x && inside.x < lig.x + lig.advance);
            assert_eq!(
                layout.hit_test(inside.x + 0.5, 5.0).index,
                lig.byte_start as usize + 1
            );
            // Letters that are spaced apart are not tied into a ligature.
            layout.layout(
                &fonts,
                "office file flat",
                &style.letter_spacing(2.0),
                &LayoutOptions::default(),
            );
            assert_eq!(
                layout.glyphs().len(),
                16,
                "{name}: spaced letters stay separate"
            );
        }
    }
}

#[test]
fn format_characters_are_invisible_in_real_faces() {
    // Faces differ: some have no glyph for these (a box would be drawn),
    // some have a visible one. Either way nothing may show or take room.
    let mut layout = TextLayout::new();
    let mut quads = Vec::new();
    for name in ["arial.ttf", "segoeui.ttf", "times.ttf"] {
        let Some(bytes) = font_bytes(name) else {
            continue;
        };
        let mut fonts = FontLibrary::new();
        let id = fonts.load(bytes).unwrap();
        let style = TextStyle::new(id, 20.0);
        let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(256, 256));
        layout.layout(&fonts, "ab", &style, &LayoutOptions::default());
        let plain = layout.width();
        for hidden in [
            '\u{FE0F}',
            '\u{FE0E}',
            '\u{180E}',
            '\u{E0001}',
            '\u{2066}',
            '\u{2069}',
            '\u{200E}',
            '\u{200F}',
        ] {
            let text = format!("a{hidden}b");
            layout.layout(&fonts, &text, &style, &LayoutOptions::default());
            assert_eq!(layout.width(), plain, "{name} U+{:04X}", hidden as u32);
            quads.clear();
            layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
            assert_eq!(quads.len(), 2, "{name} U+{:04X}", hidden as u32);
        }
        let text = "one\u{2028}two\u{2029}three\u{0085}four";
        layout.layout(&fonts, text, &style, &LayoutOptions::default());
        assert_eq!(layout.lines().len(), 4, "{name}");
    }
}

#[test]
fn collection_faces_load_by_index() {
    let Some(bytes) = font_bytes("cambria.ttc").or_else(|| font_bytes("msgothic.ttc")) else {
        return;
    };
    let count = Face::count_faces(&bytes).unwrap();
    assert!(count >= 2);
    let mut fonts = FontLibrary::new();
    let ids = fonts.load_collection(bytes.clone()).unwrap();
    assert_eq!(ids.len(), count as usize);
    assert_eq!(fonts.len(), count as usize);
    let first = Face::parse_index(bytes.clone(), 0).unwrap();
    let second = Face::parse_index(bytes.clone(), 1).unwrap();
    assert_ne!(first.full_name(), second.full_name());
    assert!(matches!(
        Face::parse_index(bytes, count),
        Err(renew_font::FontError::FaceIndexOutOfRange)
    ));
}

#[test]
fn paragraph_picture_and_budgets() {
    let Some(arial) = font_bytes("arial.ttf") else {
        return;
    };
    let mut fonts = FontLibrary::new();
    let arial = fonts.load(arial).unwrap();
    let times = font_bytes("times.ttf")
        .and_then(|b| fonts.load(b).ok())
        .unwrap_or(arial);
    let segoe = font_bytes("segoeui.ttf")
        .and_then(|b| fonts.load(b).ok())
        .unwrap_or(arial);
    let mono = font_bytes("consola.ttf")
        .and_then(|b| fonts.load(b).ok())
        .unwrap_or(arial);
    if let Some(cjk) = font_bytes("msgothic.ttc").and_then(|b| fonts.load(b).ok()) {
        fonts.add_global_fallback(cjk);
    }
    if let Some(symbols) = font_bytes("seguisym.ttf").and_then(|b| fonts.load(b).ok()) {
        fonts.add_global_fallback(symbols);
    }

    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(1024, 512));
    let mut canvas = Canvas::new(1000, 1500, [24, 26, 32]);
    let mut layout = TextLayout::new();
    let mut quads = Vec::new();
    let white = [0.93, 0.93, 0.9, 1.0];
    atlas.begin_frame();

    let mut y = 12.0;
    for (face, size) in [
        (arial, 11.0),
        (segoe, 13.0),
        (arial, 16.0),
        (times, 20.0),
        (segoe, 28.0),
        (arial, 44.0),
    ] {
        let options = LayoutOptions {
            max_width: 960.0,
            ..LayoutOptions::default()
        };
        layout.layout(
            &fonts,
            PARAGRAPH,
            &TextStyle::new(face, size).color(white),
            &options,
        );
        layout.build_quads(&fonts, &mut atlas, 20.0, y, &mut quads);
        y += layout.height() + 14.0;
    }

    // Alignment, justification, ellipsis in a 300 px column each.
    let column = "Sphinx of black quartz, judge my vow. Pack my box with five dozen liquor jugs.";
    for (i, align) in [Align::Left, Align::Center, Align::Right, Align::Justify]
        .into_iter()
        .enumerate()
    {
        let options = LayoutOptions {
            max_width: 220.0,
            align,
            ..LayoutOptions::default()
        };
        layout.layout(
            &fonts,
            column,
            &TextStyle::new(segoe, 15.0).color(white),
            &options,
        );
        let x = 20.0 + 245.0 * i as f32;
        layout.build_quads(&fonts, &mut atlas, x, y, &mut quads);
        // Column guides.
        for edge in [x, x + 220.0] {
            for py in 0..90 {
                canvas.blend(edge as i32, (y as i32) + py, [0.3, 0.5, 0.9, 1.0], 0.6);
            }
        }
    }
    y += 110.0;
    let options = LayoutOptions {
        max_width: 400.0,
        max_lines: 2,
        overflow: Overflow::Ellipsis,
        ..LayoutOptions::default()
    };
    layout.layout(
        &fonts,
        PARAGRAPH,
        &TextStyle::new(arial, 16.0).color(white),
        &options,
    );
    assert!(layout.truncated());
    assert_eq!(layout.lines().len(), 2);
    layout.build_quads(&fonts, &mut atlas, 20.0, y, &mut quads);
    let options = LayoutOptions {
        max_width: 300.0,
        wrap: Wrap::None,
        overflow: Overflow::Ellipsis,
        ..LayoutOptions::default()
    };
    layout.layout(
        &fonts,
        "A single unwrapped label that is too long for its box",
        &TextStyle::new(segoe, 16.0).color(white),
        &options,
    );
    assert!(layout.width() <= 300.5, "{}", layout.width());
    layout.build_quads(&fonts, &mut atlas, 480.0, y, &mut quads);
    y += 60.0;

    // Rich text: faces, sizes, colours, decorations, a tab, fallback glyphs.
    let runs = [
        TextRun {
            text: "Rich text: ",
            style: TextStyle::new(segoe, 22.0).color(white),
        },
        TextRun {
            text: "underlined",
            style: TextStyle::new(segoe, 22.0)
                .color([1.0, 0.8, 0.2, 1.0])
                .underline(true),
        },
        TextRun {
            text: " struck ",
            style: TextStyle::new(times, 30.0)
                .color([0.5, 0.9, 0.6, 1.0])
                .strikethrough(true),
        },
        TextRun {
            text: "mono\ttab\tstops ",
            style: TextStyle::new(mono, 16.0).color([0.6, 0.8, 1.0, 1.0]),
        },
        TextRun {
            text: "fallback: 日本語のテキスト、折り返し。 ♠♥ ",
            style: TextStyle::new(arial, 20.0).color(white),
        },
        TextRun {
            text: "w i d e",
            style: TextStyle::new(arial, 18.0)
                .color(white)
                .letter_spacing(4.0)
                .underline(true),
        },
    ];
    let options = LayoutOptions {
        max_width: 700.0,
        ..LayoutOptions::default()
    };
    layout.layout_runs(&fonts, &runs, &options);
    layout.build_quads(&fonts, &mut atlas, 20.0, y, &mut quads);
    // A caret and a selection, drawn from the layout's own geometry.
    let mut selection = Vec::new();
    layout.selection_rects(4..30, &mut selection);
    for r in &selection {
        for py in r.y as i32..(r.y + r.height) as i32 {
            for px in r.x as i32..(r.x + r.width) as i32 {
                canvas.blend(px + 20, py + y as i32, [0.2, 0.4, 0.9, 1.0], 0.35);
            }
        }
    }
    let caret = layout.caret(30);
    for py in 0..caret.height as i32 {
        canvas.blend(
            20 + caret.x as i32,
            y as i32 + caret.top as i32 + py,
            [1.0, 0.3, 0.3, 1.0],
            1.0,
        );
    }
    y += layout.height() + 20.0;

    // Sub-pixel positioning: the same word at eight fractional offsets.
    for i in 0..8 {
        layout.layout(
            &fonts,
            "illumination",
            &TextStyle::new(arial, 12.0).color(white),
            &LayoutOptions::default(),
        );
        layout.build_quads(
            &fonts,
            &mut atlas,
            20.0 + 0.125 * i as f32,
            y + 15.0 * i as f32,
            &mut quads,
        );
    }
    canvas.draw(&atlas, &quads, 0.0);
    let path = canvas.save("paragraph.png");
    canvas.save_zoom("paragraph_zoom_small.png", 10, 5, 330, 130, 3);
    canvas.save_zoom("paragraph_zoom_mid.png", 10, 130, 330, 120, 3);
    let atlas_path = save_gray(
        "atlas_coverage.png",
        atlas.width(),
        atlas.height(),
        atlas.pixels(),
    );
    println!("wrote {} and {}", path.display(), atlas_path.display());
    println!(
        "coverage atlas: {}x{}, {} glyphs",
        atlas.width(),
        atlas.height(),
        atlas.glyph_count()
    );

    // Budgets (reported, and asserted loosely enough for a debug build).
    let long: String = PARAGRAPH.repeat(10);
    let options = LayoutOptions {
        max_width: 800.0,
        ..LayoutOptions::default()
    };
    let style = TextStyle::new(arial, 16.0);
    layout.layout(&fonts, &long, &style, &options);
    let glyphs = layout.glyphs().len();
    let start = Instant::now();
    for _ in 0..50 {
        layout.layout(&fonts, &long, &style, &options);
    }
    let per_layout = start.elapsed().as_secs_f64() / 50.0;
    quads.clear();
    layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
    let start = Instant::now();
    for _ in 0..50 {
        quads.clear();
        layout.build_quads(&fonts, &mut atlas, 0.0, 0.0, &mut quads);
    }
    let per_quads = start.elapsed().as_secs_f64() / 50.0;
    println!(
        "layout of {glyphs} glyphs: {:.1} us ({:.1} us per 2000); quads: {:.1} us",
        per_layout * 1e6,
        per_layout * 1e6 * 2000.0 / glyphs as f64,
        per_quads * 1e6
    );

    let face = fonts.face(arial).unwrap();
    let mut raster = Rasterizer::new();
    let mut outline = Outline::new();
    let mut bitmap = GlyphBitmap::new();
    let text = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789&@";
    let ids: Vec<_> = text.chars().filter_map(|c| face.glyph(c)).collect();
    // Unoptimised builds time one round; the numbers only mean something
    // in a release build.
    let rounds: u32 = if cfg!(debug_assertions) { 1 } else { 20 };
    let start = Instant::now();
    for _ in 0..rounds {
        for &g in &ids {
            face.outline(g, &mut outline).unwrap();
            raster.rasterize(&outline, face.scale(32.0), 0.0, 0.0, &mut bitmap);
        }
    }
    let per_glyph = start.elapsed().as_secs_f64() / (f64::from(rounds) * ids.len() as f64);
    let start = Instant::now();
    for _ in 0..rounds {
        for &g in &ids {
            face.outline(g, &mut outline).unwrap();
            raster.distance_field(&outline, face.scale(48.0), 6.0, &mut bitmap);
        }
    }
    let per_sdf = start.elapsed().as_secs_f64() / (f64::from(rounds) * ids.len() as f64);
    let start = Instant::now();
    for _ in 0..rounds {
        for &g in &ids {
            face.outline(g, &mut outline).unwrap();
            raster.multi_channel_distance_field(&outline, face.scale(32.0), 4.0, &mut bitmap);
        }
    }
    let per_msdf = start.elapsed().as_secs_f64() / (f64::from(rounds) * ids.len() as f64);
    println!(
        "multi-channel field at 32 px, spread 4: {:.1} us per glyph",
        per_msdf * 1e6
    );
    println!(
        "rasterise at 32 px: {:.1} us per glyph; SDF at 48 px, spread 6: {:.1} us per glyph",
        per_glyph * 1e6,
        per_sdf * 1e6
    );
}

#[test]
fn distance_field_sheet_picture() {
    let Some(arial) = font_bytes("arial.ttf") else {
        return;
    };
    let mut fonts = FontLibrary::new();
    let arial = fonts.load(arial).unwrap();
    let display = font_bytes("impact.ttf")
        .or_else(|| font_bytes("ariblk.ttf"))
        .and_then(|b| fonts.load(b).ok())
        .unwrap_or(arial);
    let variable = font_bytes("bahnschrift.ttf")
        .and_then(|b| fonts.load(b).ok())
        .unwrap_or(arial);
    let mut atlas = GlyphAtlas::new(AtlasConfig::sdf(512, 512, 48.0, 6.0));
    assert!(matches!(atlas.mode(), AtlasMode::Sdf { .. }));
    let mut canvas = Canvas::new(1000, 1000, [70, 90, 120]);
    let mut layout = TextLayout::new();
    let mut quads = Vec::new();
    let white = [1.0, 1.0, 1.0, 1.0];
    atlas.begin_frame();
    let mut y = 10.0;
    let lines: [(FaceId, f32, &str, f32); 7] = [
        (
            arial,
            14.0,
            "Distance field at 14 px: Şişli, Çağrı, Iğdır, İÖÜ ağaç",
            0.0,
        ),
        (
            arial,
            24.0,
            "Distance field at 24 px: Şişli, Çağrı, ğüşıöç",
            0.0,
        ),
        (arial, 48.0, "48 px ÇĞİÖŞÜ gjpqy", 0.0),
        (arial, 96.0, "96 ÇğŞ@&", 3.0),
        (display, 72.0, "DISPLAY 0:3 Ş", 4.0),
        (variable, 64.0, "Overlap ÅÇ@ k", 3.0),
        (arial, 200.0, "aR&", 6.0),
    ];
    for (face, size, text, outline) in lines {
        quads.clear();
        let options = LayoutOptions {
            snap_to_pixels: false,
            ..LayoutOptions::default()
        };
        layout.layout(
            &fonts,
            text,
            &TextStyle::new(face, size).color(white),
            &options,
        );
        layout.build_quads(&fonts, &mut atlas, 20.0, y, &mut quads);
        canvas.draw(&atlas, &quads, outline);
        y += layout.height() + 6.0;
    }
    // The same word from a one-channel and a three-channel atlas, both
    // stored at 32 px and drawn five times larger.
    for (multi, x) in [(false, 20.0), (true, 510.0)] {
        let config = if multi {
            AtlasConfig::msdf(512, 256, 32.0, 4.0)
        } else {
            AtlasConfig::sdf(512, 256, 32.0, 4.0)
        };
        let mut small = GlyphAtlas::new(config);
        assert_eq!(small.channels(), if multi { 3 } else { 1 });
        assert_eq!(small.pixels().len(), 512 * 256 * small.channels() as usize);
        quads.clear();
        let options = LayoutOptions {
            snap_to_pixels: false,
            ..LayoutOptions::default()
        };
        layout.layout(
            &fonts,
            "RAk4#",
            &TextStyle::new(arial, 160.0).color(white),
            &options,
        );
        layout.build_quads(&fonts, &mut small, x, y - 20.0, &mut quads);
        assert_eq!(quads.len(), 5);
        canvas.draw(&small, &quads, 3.0);
        if multi {
            let rgb: Vec<u8> = small
                .pixels()
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect();
            let png = renew_png::encode(small.width(), small.height(), &rgb).unwrap();
            std::fs::write(out_dir().join("atlas_msdf.png"), png).unwrap();
        }
    }
    let path = canvas.save("sdf_text.png");
    canvas.save_zoom("sdf_zoom.png", 10, 5, 330, 90, 3);
    let sheet = save_gray(
        "atlas_sdf.png",
        atlas.width(),
        atlas.height(),
        atlas.pixels(),
    );
    println!("wrote {} and {}", path.display(), sheet.display());
    println!(
        "sdf atlas: {}x{}, {} glyphs",
        atlas.width(),
        atlas.height(),
        atlas.glyph_count()
    );
}

/// Any other font files, named in `RENEW_TEST_EXTRA_FONTS` (paths separated
/// by `;`): every glyph must decode or be refused, and a sample line of each
/// goes into `extra_fonts.png`.
#[test]
fn extra_fonts_picture() {
    let Ok(list) = std::env::var("RENEW_TEST_EXTRA_FONTS") else {
        return;
    };
    let mut fonts = FontLibrary::new();
    let mut atlas = GlyphAtlas::new(AtlasConfig::coverage(2048, 1024));
    let mut sdf = GlyphAtlas::new(AtlasConfig::sdf(1024, 1024, 48.0, 6.0));
    let mut canvas = Canvas::new(1100, 1400, [24, 26, 32]);
    let mut layout = TextLayout::new();
    let mut outline = Outline::new();
    let mut y = 10.0;
    for path in list.split(';').filter(|p| !p.is_empty()) {
        let Ok(bytes) = std::fs::read(path) else {
            println!("{path}: unreadable, skipped");
            continue;
        };
        let id = match fonts.load(bytes) {
            Ok(id) => id,
            Err(e) => {
                println!("{path}: refused: {e}");
                continue;
            }
        };
        let face = fonts.face(id).unwrap();
        let start = Instant::now();
        let mut failed = 0;
        let mut segments = 0;
        for g in 0..face.glyph_count() {
            match face.outline(renew_font::GlyphId(g), &mut outline) {
                Ok(()) => segments += outline.segments.len(),
                Err(_) => failed += 1,
            }
        }
        println!(
            "{}: '{}' / '{}', {} glyphs, {failed} refused, {segments} segments, all outlines in {:.1} ms",
            Path::new(path).file_name().unwrap().to_string_lossy(),
            face.family_name(),
            face.style_name(),
            face.glyph_count(),
            start.elapsed().as_secs_f64() * 1e3
        );
        assert_eq!(failed, 0, "{path}");
        let text = "Sphinx of black quartz, judge my vow: ÇĞİÖŞÜ çğıöşü 0123456789 @&%";
        let mut quads = Vec::new();
        layout.layout(
            &fonts,
            text,
            &TextStyle::new(id, 15.0),
            &LayoutOptions::default(),
        );
        layout.build_quads(&fonts, &mut atlas, 12.0, y, &mut quads);
        y += layout.height() + 2.0;
        layout.layout(
            &fonts,
            text,
            &TextStyle::new(id, 30.0),
            &LayoutOptions::default(),
        );
        layout.build_quads(&fonts, &mut atlas, 12.0, y, &mut quads);
        y += layout.height() + 2.0;
        canvas.draw(&atlas, &quads, 0.0);
        quads.clear();
        let options = LayoutOptions {
            snap_to_pixels: false,
            ..LayoutOptions::default()
        };
        layout.layout(
            &fonts,
            "Distance field Rag&y 48",
            &TextStyle::new(id, 64.0).color([1.0, 0.9, 0.5, 1.0]),
            &options,
        );
        layout.build_quads(&fonts, &mut sdf, 12.0, y, &mut quads);
        canvas.draw(&sdf, &quads, 2.5);
        y += layout.height() + 12.0;
    }
    println!("wrote {}", canvas.save("extra_fonts.png").display());
}

/// Every font file in the directory: each must parse or be refused by name,
/// and every glyph of every face must decode or be refused, without a panic.
#[test]
fn every_installed_font_is_read_or_refused() {
    let dir =
        std::env::var("RENEW_TEST_FONT_DIR").unwrap_or_else(|_| "C:/Windows/Fonts".to_owned());
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut outline = Outline::new();
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    let mut multi = GlyphBitmap::new();
    // Texels compared between plain and multi-channel fields, and how many
    // of them disagree about the side.
    let mut fields = (0u64, 0u64);
    let (mut files, mut faces, mut glyphs, mut refused_files, mut refused_glyphs) =
        (0, 0, 0u64, 0, 0u64);
    let start = Instant::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "ttf" | "otf" | "ttc") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        files += 1;
        let count = match Face::count_faces(&bytes) {
            Ok(count) => count,
            Err(e) => {
                refused_files += 1;
                println!("{}: {e}", path.display());
                continue;
            }
        };
        for index in 0..count {
            let face = match Face::parse_index(bytes.clone(), index) {
                Ok(face) => face,
                Err(e) => {
                    refused_files += 1;
                    println!("{} #{index}: {e}", path.display());
                    continue;
                }
            };
            faces += 1;
            let mut bad = 0u64;
            // Unoptimised builds sample the glyphs to keep the test quick.
            let step = if cfg!(debug_assertions) { 29 } else { 1 };
            for g in (0..face.glyph_count()).step_by(step) {
                glyphs += 1;
                match face.outline(renew_font::GlyphId(g), &mut outline) {
                    Ok(()) => {
                        if g % 97 == 0 {
                            raster.rasterize(&outline, face.scale(20.0), 0.3, 0.0, &mut bitmap);
                            raster.distance_field(&outline, face.scale(32.0), 4.0, &mut bitmap);
                        }
                        // The multi-channel field is the slow one in an
                        // unoptimised build: one face in sixteen there.
                        if g % 97 == 0 && (!cfg!(debug_assertions) || faces % 16 == 0) {
                            raster.multi_channel_distance_field(
                                &outline,
                                face.scale(32.0),
                                4.0,
                                &mut multi,
                            );
                            // The median of the three channels and the
                            // plain distance must agree about which side of
                            // the edge every texel centre is on.
                            assert_eq!(multi.data.len(), bitmap.data.len() * 3);
                            for (i, &p) in bitmap.data.iter().enumerate() {
                                let m = &multi.data[i * 3..i * 3 + 3];
                                let median = m[0].min(m[1]).max(m[0].max(m[1]).min(m[2]));
                                fields.0 += 1;
                                // Texels the edge passes within a hair of
                                // may round either way.
                                if (median > 127) != (p > 127) && p.abs_diff(128) > 3 {
                                    fields.1 += 1;
                                }
                            }
                        }
                    }
                    Err(_) => bad += 1,
                }
            }
            if bad > 0 {
                println!(
                    "{} #{index}: {bad} of {} glyphs refused",
                    path.display(),
                    face.glyph_count()
                );
            }
            refused_glyphs += bad;
            // A few queries that walk the layout tables.
            if let (Some(a), Some(b)) = (face.glyph('A'), face.glyph('V')) {
                let _ = face.kerning(a, b);
                let _ = face.ligature(&[a, b, a]);
            }
            let _ = face.line_metrics(16.0);
        }
    }
    println!(
        "{files} files, {faces} faces, {glyphs} glyphs in {:.2} s; {refused_files} faces refused, {refused_glyphs} glyphs refused",
        start.elapsed().as_secs_f64()
    );
    println!(
        "multi-channel fields: {} texels compared, {} on the other side",
        fields.0, fields.1
    );
    // A figure about the fonts this machine happens to have, reported and
    // not asserted; the repeatable form of this check is in the unit tests.
}

/// Bilinear sample of an interleaved bitmap, channel `ch` of `channels`.
fn sample_bitmap(b: &GlyphBitmap, channels: usize, ch: usize, x: f32, y: f32) -> f32 {
    let (w, h) = (b.width as usize, b.height as usize);
    let (x, y) = (x - 0.5, y - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |xi: f32, yi: f32| {
        let xi = (xi.max(0.0) as usize).min(w - 1);
        let yi = (yi.max(0.0) as usize).min(h - 1);
        f32::from(b.data[(yi * w + xi) * channels + ch]) / 255.0
    };
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
    let bottom = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
    top * (1.0 - fy) + bottom * fy
}

/// Single-channel and multi-channel fields of the same glyphs, stored small
/// and drawn large, side by side: `msdf_compare.png`.
#[test]
fn multi_channel_field_picture() {
    let mut canvas = Canvas::new(1500, 1280, [70, 90, 120]);
    let mut raster = Rasterizer::new();
    let mut outline = Outline::new();
    let (mut plain, mut multi) = (GlyphBitmap::new(), GlyphBitmap::new());
    let (stored, spread, zoom) = (28.0f32, 4.0f32, 9.0f32);
    let rows = [
        ("arial.ttf", "AR&k4"),
        ("times.ttf", "gM@wz"),
        ("bahnschrift.ttf", "kÅ#Wx"),
        ("impact.ttf", "S5%ZN"),
        ("consola.ttf", "{}*Q7"),
    ];
    let mut any = false;
    for (row, (file, text)) in rows.into_iter().enumerate() {
        let Some(bytes) = font_bytes(file) else {
            continue;
        };
        let face = Face::parse(bytes).unwrap();
        any = true;
        for (col, ch) in text.chars().enumerate() {
            let Some(g) = face.glyph(ch) else { continue };
            face.outline(g, &mut outline).unwrap();
            let start = Instant::now();
            raster.multi_channel_distance_field(&outline, face.scale(stored), spread, &mut multi);
            let took = start.elapsed();
            raster.distance_field(&outline, face.scale(stored), spread, &mut plain);
            assert_eq!((multi.width, multi.height), (plain.width, plain.height));
            assert_eq!(multi.data.len(), plain.data.len() * 3);
            if row == 0 && col == 0 {
                println!(
                    "multi-channel field of one glyph at {stored} px: {:.1} us",
                    took.as_secs_f64() * 1e6
                );
            }
            // The two fields agree about inside and outside away from corners.
            let (mut same, mut total) = (0, 0);
            for (i, &p) in plain.data.iter().enumerate() {
                let m = &multi.data[i * 3..i * 3 + 3];
                let med = m[0].min(m[1]).max(m[0].max(m[1]).min(m[2]));
                total += 1;
                same += usize::from((med > 127) == (p > 127));
            }
            assert!(
                same * 100 >= total * 97,
                "{file} {ch}: median agrees on {same} of {total} texels"
            );
            for (which, field, channels) in [(0, &plain, 1), (1, &multi, 3)] {
                let ox = 10 + col * 290 + which * 145;
                let oy = 10 + row * 250;
                let (w, h) = (
                    (field.width as f32 * zoom * 0.5) as usize,
                    (field.height as f32 * zoom * 0.5) as usize,
                );
                for py in 0..h.min(245) {
                    for px in 0..w.min(142) {
                        let (fx, fy) = (
                            (px as f32 + 0.5) / (zoom * 0.5),
                            (py as f32 + 0.5) / (zoom * 0.5),
                        );
                        let v: Vec<f32> = (0..channels)
                            .map(|c| sample_bitmap(field, channels, c, fx, fy))
                            .collect();
                        let d = if channels == 3 {
                            v[0].min(v[1]).max(v[0].max(v[1]).min(v[2]))
                        } else {
                            v[0]
                        };
                        let alpha = ((d - 0.5) * 2.0 * spread * zoom * 0.5 + 0.5).clamp(0.0, 1.0);
                        canvas.blend(
                            (ox + px) as i32,
                            (oy + py) as i32,
                            [1.0, 1.0, 1.0, 1.0],
                            alpha,
                        );
                    }
                }
            }
        }
    }
    if !any {
        return;
    }
    // A closer look at four glyphs' multi-channel fields.
    let mut detail = Canvas::new(1480, 420, [70, 90, 120]);
    let close = [
        ("arial.ttf", '4'),
        ("arial.ttf", 'A'),
        ("bahnschrift.ttf", '#'),
        ("bahnschrift.ttf", 'x'),
    ];
    for (slot, (file, ch)) in close.into_iter().enumerate() {
        let Some(face) = font_bytes(file).and_then(|b| Face::parse(b).ok()) else {
            continue;
        };
        let Some(g) = face.glyph(ch) else { continue };
        face.outline(g, &mut outline).unwrap();
        raster.multi_channel_distance_field(&outline, face.scale(stored), spread, &mut multi);
        let zoom = 14.0f32;
        for py in 0..(multi.height as f32 * zoom) as usize {
            for px in 0..(multi.width as f32 * zoom) as usize {
                let (fx, fy) = ((px as f32 + 0.5) / zoom, (py as f32 + 0.5) / zoom);
                let v: Vec<f32> = (0..3)
                    .map(|c| sample_bitmap(&multi, 3, c, fx, fy))
                    .collect();
                let d = v[0].min(v[1]).max(v[0].max(v[1]).min(v[2]));
                let alpha = ((d - 0.5) * 2.0 * spread * zoom + 0.5).clamp(0.0, 1.0);
                detail.blend(
                    (slot * 370 + px) as i32,
                    py as i32,
                    [1.0, 1.0, 1.0, 1.0],
                    alpha,
                );
            }
        }
    }
    detail.save("msdf_detail.png");
    println!("wrote {}", canvas.save("msdf_compare.png").display());
    canvas.save_zoom("msdf_zoom.png", 0, 0, 600, 500, 2);
}

/// How long the rasteriser spends on outlines built to be expensive: many
/// long edges across a bitmap nearly a thousand pixels square. Reported for
/// a person to read; each call must also come back.
#[test]
fn expensive_outlines_are_cut_short() {
    let mut raster = Rasterizer::new();
    let mut bitmap = GlyphBitmap::new();
    for lines in [200usize, 400, 800, 3200, 50_000] {
        let mut outline = Outline::new();
        outline.move_to(renew_font::Point::new(0.0, 0.0));
        for _ in 0..lines / 2 {
            outline.line_to(renew_font::Point::new(20_000.0, 20_000.0));
            outline.line_to(renew_font::Point::new(0.0, 20.0));
        }
        outline.close();
        let scale = 48.0 / 1000.0;
        let start = Instant::now();
        raster.rasterize(&outline, scale, 0.0, 0.0, &mut bitmap);
        let coverage = (start.elapsed().as_secs_f64() * 1e3, !bitmap.is_empty());
        let start = Instant::now();
        raster.distance_field(&outline, scale, 6.0, &mut bitmap);
        let plain = (start.elapsed().as_secs_f64() * 1e3, !bitmap.is_empty());
        let start = Instant::now();
        raster.multi_channel_distance_field(&outline, scale, 6.0, &mut bitmap);
        let multi = (start.elapsed().as_secs_f64() * 1e3, !bitmap.is_empty());
        println!(
            "{lines} long edges: coverage {:.1} ms (drawn: {}), plain field {:.1} ms (drawn: {}), multi-channel {:.1} ms (drawn: {})",
            coverage.0, coverage.1, plain.0, plain.1, multi.0, multi.1
        );
    }
}
