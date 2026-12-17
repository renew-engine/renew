//! The asset subcommands (`texture`, `atlas`, `font-bake`, `navmesh-bake`,
//! `asset-info`, `image-info`, `audio-info`, `doc`, `templates`) and the
//! child-process runner, as library calls on files built here.

// A test file: helpers outside `#[test]` functions set scenes up with
// `expect`, and a fixture is arithmetic between small counts.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use renew_cli::cli::{self, Parsed};
use renew_cli::json::Value;
use renew_cli::tasks::process::{self, Stream};
use renew_cli::tasks::{self, Context, Limits, Observer, Outcome, Quiet, TaskError};
use renew_image::{Image, PixelFormat};

fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("media-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn parse(words: &[&str]) -> cli::Invocation {
    let words: Vec<String> = words.iter().map(ToString::to_string).collect();
    match cli::parse(&words) {
        Ok(Parsed::Run(invocation)) => invocation,
        other => panic!("{words:?} did not parse to a run: {other:?}"),
    }
}

fn context(cwd: &Path) -> Context {
    Context {
        cwd: cwd.to_path_buf(),
        limits: Limits::default(),
        engine: None,
    }
}

fn go(words: &[&str], cwd: &Path) -> Result<Outcome, TaskError> {
    tasks::run(&parse(words), &context(cwd), &mut Quiet)
}

fn fail(words: &[&str], cwd: &Path) -> String {
    match go(words, cwd) {
        Ok(outcome) => panic!("{words:?} succeeded: {}", outcome.text),
        Err(error) => error.0,
    }
}

fn text<'a>(outcome: &'a Outcome, name: &str) -> &'a str {
    outcome
        .field(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no string field `{name}` in {:?}", outcome.fields))
}

fn number(outcome: &Outcome, name: &str) -> i64 {
    match outcome.field(name) {
        Some(Value::Number(n)) => *n,
        other => panic!("no number field `{name}`: {other:?}"),
    }
}

/// A `width` x `height` image whose pixels vary, as PNG bytes.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[(x * 40) as u8, (y * 40) as u8, 128, 255]);
        }
    }
    let image = Image::from_raw(width, height, PixelFormat::Rgba8, true, pixels).expect("an image");
    renew_image::encode_png(&image).expect("png")
}

fn float_image(width: u32, height: u32) -> Image {
    let mut bytes = Vec::new();
    for i in 0..width * height {
        for value in [i as f32 * 0.25, 0.5, 0.125, 1.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    Image::from_raw(width, height, PixelFormat::Rgba32F, false, bytes).expect("a float image")
}

#[test]
fn a_texture_is_resized_and_written_in_the_format_its_name_asks_for() {
    let dir = scratch("texture-formats");
    fs::write(dir.join("in.png"), png(8, 8)).expect("input");
    for extension in ["png", "tga", "bmp", "qoi", "exr", "hdr", "dds"] {
        let out = format!("out.{extension}");
        let outcome = go(
            &[
                "texture", "--from", "in.png", "--out", &out, "--resize", "4x2",
            ],
            &dir,
        )
        .unwrap_or_else(|error| panic!("{extension}: {error}"));
        assert_eq!(number(&outcome, "width"), 4, "{extension}");
        assert_eq!(number(&outcome, "height"), 2, "{extension}");
        assert_eq!(number(&outcome, "levels"), 1, "{extension}");
        assert!(dir.join(&out).is_file(), "{extension} was not written");
        // What was written reads back as the size that was reported.
        let info = go(&["image-info", "--from", &out], &dir).expect("reads back");
        assert_eq!(number(&info, "width"), 4, "{extension}");
        assert_eq!(number(&info, "height"), 2, "{extension}");
    }
    let png_info = go(&["image-info", "--from", "out.png"], &dir).expect("png facts");
    assert_eq!(text(&png_info, "file_format"), "Png");
    assert!(png_info.text.contains("4x2"), "{}", png_info.text);
    assert_eq!(number(&png_info, "channels"), 4);
}

#[test]
fn a_texture_becomes_a_compressed_mip_chain() {
    let dir = scratch("texture-dds");
    fs::write(dir.join("in.png"), png(8, 8)).expect("input");
    let outcome = go(
        &[
            "texture",
            "--from",
            "in.png",
            "--out",
            "out.dds",
            "--mips",
            "--compress",
            "bc1",
        ],
        &dir,
    )
    .expect("compressed");
    assert_eq!(number(&outcome, "levels"), 4, "8, 4, 2, 1");
    assert_eq!(text(&outcome, "format"), "Bc1");
    assert!(outcome.text.contains("4 levels"), "{}", outcome.text);
    let info = go(&["image-info", "--from", "out.dds"], &dir).expect("dds facts");
    assert_eq!(number(&info, "mip_levels"), 4);
    assert_eq!(text(&info, "pixel_format"), "Bc1");

    for kind in ["bc3", "bc4", "bc5"] {
        let outcome = go(
            &[
                "texture",
                "--from",
                "in.png",
                "--out",
                "other.dds",
                "--compress",
                kind,
            ],
            &dir,
        )
        .unwrap_or_else(|error| panic!("{kind}: {error}"));
        assert_eq!(number(&outcome, "levels"), 1);
        assert_eq!(text(&outcome, "format").to_lowercase(), kind);
        let info = go(&["image-info", "--from", "other.dds"], &dir).expect("facts");
        let channels = match kind {
            "bc4" => 1,
            "bc5" => 2,
            _ => 4,
        };
        assert_eq!(number(&info, "channels"), channels, "{kind}");
    }

    // Mips alone keep the pixel format, and `--linear` turns sRGB off.
    let outcome = go(
        &[
            "texture",
            "--from",
            "in.png",
            "--out",
            "linear.dds",
            "--mips",
            "--linear",
        ],
        &dir,
    )
    .expect("linear mips");
    assert_eq!(outcome.field("srgb"), Some(&Value::Bool(false)));
    assert_eq!(number(&outcome, "levels"), 4);
    let srgb = go(&["texture", "--from", "in.png", "--out", "srgb.png"], &dir).expect("copy");
    assert_eq!(srgb.field("srgb"), Some(&Value::Bool(true)));
}

#[test]
fn a_float_image_is_compressed_through_eight_bit_pixels() {
    let dir = scratch("texture-float");
    fs::write(
        dir.join("in.hdr"),
        renew_image::encode_hdr(&float_image(4, 4)).expect("hdr"),
    )
    .expect("input");
    let outcome = go(
        &[
            "texture",
            "--from",
            "in.hdr",
            "--out",
            "out.dds",
            "--compress",
            "bc1",
        ],
        &dir,
    )
    .expect("compressed");
    assert_eq!(text(&outcome, "format"), "Bc1");
    // A float image keeps its precision where the format can: written back
    // as EXR it stays a float image, and as PNG it becomes eight-bit.
    let exr = go(&["texture", "--from", "in.hdr", "--out", "out.exr"], &dir).expect("exr");
    assert_eq!(text(&exr, "format"), "Rgba32F");
    let eight = go(&["texture", "--from", "in.hdr", "--out", "out.png"], &dir).expect("png");
    assert_eq!(number(&eight, "width"), 4);
    let tga = go(&["texture", "--from", "in.hdr", "--out", "out.tga"], &dir).expect("tga");
    assert_eq!(number(&tga, "height"), 4);
}

#[test]
fn texture_refusals_name_what_was_wrong() {
    let dir = scratch("texture-refusals");
    fs::write(dir.join("in.png"), png(4, 4)).expect("input");
    for (words, expected) in [
        (
            vec!["texture", "--from", "in.png", "--out", "o.png", "--mips"],
            "give --out a .dds name",
        ),
        (
            vec![
                "texture",
                "--from",
                "in.png",
                "--out",
                "o.png",
                "--compress",
                "bc1",
            ],
            "give --out a .dds name",
        ),
        (
            vec!["texture", "--from", "in.png", "--out", "o.xyz"],
            "`.xyz` is not a format this writes",
        ),
        (
            vec![
                "texture",
                "--from",
                "in.png",
                "--out",
                "o.dds",
                "--compress",
                "bc9",
            ],
            "the formats are bc1, bc3, bc4 and bc5",
        ),
        (
            vec![
                "texture", "--from", "in.png", "--out", "o.png", "--resize", "0x0",
            ],
            "expected WIDTHxHEIGHT",
        ),
        (
            vec![
                "texture", "--from", "in.png", "--out", "o.png", "--resize", "20000x4",
            ],
            "at most 16384 pixels",
        ),
        (
            vec!["texture", "--from", "missing.png", "--out", "o.png"],
            "cannot read",
        ),
        (vec!["image-info", "--from", "missing.png"], "cannot read"),
    ] {
        let message = fail(&words, &dir);
        assert!(message.contains(expected), "{words:?}: {message}");
    }
    fs::write(dir.join("junk.png"), b"not an image at all").expect("junk");
    let message = fail(&["texture", "--from", "junk.png", "--out", "o.png"], &dir);
    assert!(message.contains("junk.png"), "{message}");
    let message = fail(&["image-info", "--from", "junk.png"], &dir);
    assert!(
        message.contains("not an image format this reads"),
        "{message}"
    );
    assert!(!dir.join("o.png").exists(), "a refusal left a file behind");
}

#[test]
fn an_atlas_packs_a_directory_tree_and_reports_each_rectangle() {
    let dir = scratch("atlas");
    fs::create_dir_all(dir.join("sprites/nested")).expect("dirs");
    fs::write(dir.join("sprites/a.png"), png(6, 4)).expect("a");
    fs::write(dir.join("sprites/nested/b.png"), png(3, 3)).expect("b");
    fs::write(dir.join("sprites/c.bmp"), {
        let image =
            Image::from_raw(2, 5, PixelFormat::Rgba8, true, vec![200; 2 * 5 * 4]).expect("image");
        renew_image::encode_bmp(&image).expect("bmp")
    })
    .expect("c");
    fs::write(dir.join("sprites/notes.txt"), "not an image").expect("txt");

    let outcome = go(
        &[
            "atlas",
            "--from",
            "sprites",
            "--out",
            "atlas.png",
            "--table",
            "out/atlas.json",
            "--padding",
            "2",
            "--max-size",
            "64x64",
        ],
        &dir,
    )
    .expect("packed");
    assert!(outcome.text.contains("packed 3 images"), "{}", outcome.text);
    let entries = outcome
        .field("entries")
        .and_then(Value::as_array)
        .expect("entries");
    let names: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, ["a.png", "c.bmp", "nested/b.png"]);
    let sizes: Vec<(i64, i64)> = entries
        .iter()
        .map(|entry| match (entry.get("width"), entry.get("height")) {
            (Some(Value::Number(w)), Some(Value::Number(h))) => (*w, *h),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(sizes, [(6, 4), (2, 5), (3, 3)]);
    let info = go(&["image-info", "--from", "atlas.png"], &dir).expect("atlas readable");
    assert_eq!(number(&info, "width"), number(&outcome, "width"));
    let table = fs::read_to_string(dir.join("out/atlas.json")).expect("table");
    let table = renew_cli::json::parse(&table).expect("table is JSON");
    assert_eq!(table.get("schema_version"), Some(&Value::Number(1)));
    assert_eq!(
        table
            .get("entries")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(3)
    );
}

#[test]
fn atlas_refusals_name_what_was_wrong() {
    let dir = scratch("atlas-refusals");
    fs::create_dir_all(dir.join("empty")).expect("dirs");
    fs::create_dir_all(dir.join("big")).expect("dirs");
    fs::write(dir.join("big/large.png"), png(32, 32)).expect("large");
    fs::create_dir_all(dir.join("broken")).expect("dirs");
    fs::write(dir.join("broken/bad.png"), b"garbage").expect("bad");
    fs::write(dir.join("file.txt"), "x").expect("file");
    for (words, expected) in [
        (
            vec!["atlas", "--from", "file.txt", "--out", "a.png"],
            "is not a directory",
        ),
        (
            vec!["atlas", "--from", "empty", "--out", "a.png"],
            "holds no PNG",
        ),
        (
            vec![
                "atlas",
                "--from",
                "big",
                "--out",
                "a.png",
                "--max-size",
                "16x16",
            ],
            "big",
        ),
        (
            vec!["atlas", "--from", "broken", "--out", "a.png"],
            "bad.png",
        ),
        (
            vec![
                "atlas",
                "--from",
                "big",
                "--out",
                "a.png",
                "--max-size",
                "huge",
            ],
            "expected WIDTHxHEIGHT",
        ),
        (
            vec!["atlas", "--from", "big", "--out", "a.png", "--padding", "x"],
            "not a number this flag accepts",
        ),
    ] {
        let message = fail(&words, &dir);
        assert!(message.contains(expected), "{words:?}: {message}");
    }
    assert!(!dir.join("a.png").exists());
}

/// Big-endian helpers for a font assembled in memory.
fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn square_glyph() -> Vec<u8> {
    let points: [(i16, i16); 4] = [(0, 0), (0, 700), (500, 700), (500, 0)];
    let mut g = Vec::new();
    g.extend_from_slice(&1_i16.to_be_bytes());
    for value in [0_i16, 0, 500, 700] {
        g.extend_from_slice(&value.to_be_bytes());
    }
    be16(&mut g, 3);
    be16(&mut g, 0);
    g.extend_from_slice(&[1, 1, 1, 1]);
    let mut previous = 0;
    for (x, _) in points {
        g.extend_from_slice(&(x - previous).to_be_bytes());
        previous = x;
    }
    previous = 0;
    for (_, y) in points {
        g.extend_from_slice(&(y - previous).to_be_bytes());
        previous = y;
    }
    if g.len() % 2 == 1 {
        g.push(0);
    }
    g
}

/// A TrueType font with a space, 'A' and 'B' (both squares) and the
/// mandatory missing glyph, 1000 units to the em.
fn font() -> Vec<u8> {
    let glyphs = [square_glyph(), Vec::new(), square_glyph(), square_glyph()];
    let count = glyphs.len() as u16;
    let mut head = vec![0_u8; 54];
    head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
    let mut hhea = vec![0_u8; 36];
    hhea[4..6].copy_from_slice(&800_i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200_i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    let mut maxp = vec![0_u8; 32];
    maxp[4..6].copy_from_slice(&count.to_be_bytes());
    let mut hmtx = Vec::new();
    for g in 0..count {
        be16(&mut hmtx, if g == 1 { 300 } else { 600 });
        be16(&mut hmtx, 0);
    }
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for g in &glyphs {
        be16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
    }
    be16(&mut loca, (glyf.len() / 2) as u16);
    // cmap format 4: ' ' -> 1, 'A'..'B' -> 2..3.
    let segments: [(u16, u16, u16); 3] = [
        (0x20, 0x20, 1_u16.wrapping_sub(0x20)),
        (0x41, 0x42, 2_u16.wrapping_sub(0x41)),
        (0xFFFF, 0xFFFF, 1),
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
    for _ in &segments {
        be16(&mut sub, 0);
    }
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

#[test]
fn a_font_bakes_to_an_atlas_and_a_glyph_table() {
    let dir = scratch("font");
    fs::write(dir.join("f.ttf"), font()).expect("font");
    let outcome = go(
        &[
            "font-bake",
            "--from",
            "f.ttf",
            "--out",
            "coverage.png",
            "--chars",
            "AB! A",
            "--size",
            "20",
            "--atlas",
            "128x128",
            "--table",
            "t/glyphs.json",
        ],
        &dir,
    )
    .expect("baked");
    // The repeated 'A' counts once; '!' has no glyph.
    assert_eq!(number(&outcome, "glyph_count"), 3, "{}", outcome.text);
    let missing = outcome
        .field("missing")
        .and_then(Value::as_array)
        .expect("missing");
    assert_eq!(missing, [Value::String("!".to_string())]);
    assert!(
        outcome.text.contains("no glyph for 1 of the characters: !"),
        "{}",
        outcome.text
    );
    assert_eq!(text(&outcome, "mode"), "coverage");
    let glyphs = outcome
        .field("glyphs")
        .and_then(Value::as_array)
        .expect("glyphs");
    let a = glyphs
        .iter()
        .find(|glyph| glyph.get("char").and_then(Value::as_str) == Some("A"))
        .expect("A");
    assert_eq!(a.get("codepoint"), Some(&Value::Number(65)));
    // 600 units of 1000 at 20 px.
    assert!(
        matches!(a.get("advance"), Some(Value::Float(advance)) if (advance - 12.0).abs() < 1e-3),
        "{a:?}"
    );
    assert!(a.get("width").is_some(), "a drawn glyph has a rectangle");
    let space = glyphs
        .iter()
        .find(|glyph| glyph.get("char").and_then(Value::as_str) == Some(" "))
        .expect("space");
    assert!(space.get("width").is_none(), "a space draws nothing");
    let info = go(&["image-info", "--from", "coverage.png"], &dir).expect("atlas");
    assert_eq!(number(&info, "width"), 128);
    assert_eq!(number(&info, "channels"), 1);
    let table = fs::read_to_string(dir.join("t/glyphs.json")).expect("table");
    let table = renew_cli::json::parse(&table).expect("JSON");
    assert_eq!(table.get("mode").and_then(Value::as_str), Some("coverage"));
    assert!(table.get("ascent").is_some());

    for mode in ["sdf", "msdf"] {
        let out = format!("{mode}.png");
        let outcome = go(
            &[
                "font-bake",
                "--from",
                "f.ttf",
                "--out",
                &out,
                "--chars",
                "AB",
                "--mode",
                mode,
                "--size",
                "24",
                "--spread",
                "3",
                "--atlas",
                "128x128",
            ],
            &dir,
        )
        .unwrap_or_else(|error| panic!("{mode}: {error}"));
        assert_eq!(text(&outcome, "mode"), mode);
        let info = go(&["image-info", "--from", &out], &dir).expect("atlas");
        let channels = number(&info, "channels");
        assert_eq!(channels, if mode == "msdf" { 4 } else { 1 }, "{mode}");
    }
}

#[test]
fn font_refusals_name_what_was_wrong() {
    let dir = scratch("font-refusals");
    fs::write(dir.join("f.ttf"), font()).expect("font");
    fs::write(dir.join("bad.ttf"), b"not a font at all, just words").expect("bad");
    let base = ["font-bake", "--from", "f.ttf", "--out", "o.png"];
    for (extra, expected) in [
        (vec!["--size", "2"], "--size: 4 to 512"),
        (vec!["--size", "x"], "not a number this flag accepts"),
        (vec!["--spread", "100"], "--spread: 1 to 64"),
        (vec!["--atlas", "9000x9000"], "at most 8192"),
        (
            vec!["--mode", "fancy"],
            "the modes are coverage, sdf and msdf",
        ),
        (vec!["--atlas", "16x16", "--size", "64"], "did not fit"),
    ] {
        let mut words = base.to_vec();
        words.extend(extra.iter());
        let message = fail(&words, &dir);
        assert!(message.contains(expected), "{extra:?}: {message}");
    }
    let message = fail(&["font-bake", "--from", "bad.ttf", "--out", "o.png"], &dir);
    assert!(message.contains("bad.ttf"), "{message}");
    let message = fail(&["font-bake", "--from", "none.ttf", "--out", "o.png"], &dir);
    assert!(message.contains("cannot read"), "{message}");
    let too_many: String = std::iter::repeat_n('A', 70_000).collect();
    let message = fail(
        &[
            "font-bake",
            "--from",
            "f.ttf",
            "--out",
            "o.png",
            "--chars",
            &too_many,
        ],
        &dir,
    );
    assert!(message.contains("at most 65536"), "{message}");
}

const FLOOR: &str = "v -5 0 -5\nv 5 0 -5\nv 5 0 5\nv -5 0 5\nf 1 3 2\nf 1 4 3\n";

#[test]
fn a_navigation_mesh_is_baked_from_a_floor() {
    let dir = scratch("navmesh");
    fs::write(dir.join("floor.obj"), FLOOR).expect("model");
    let outcome = go(
        &[
            "navmesh-bake",
            "--from",
            "floor.obj",
            "--out",
            "nav/floor.obj",
            "--cell-size",
            "0.5",
            "--cell-height",
            "0.25",
            "--agent-radius",
            "0.5",
            "--agent-height",
            "2",
            "--max-climb",
            "0.5",
            "--max-slope",
            "40",
        ],
        &dir,
    )
    .expect("baked");
    assert_eq!(number(&outcome, "triangles"), 2);
    assert!(number(&outcome, "polygons") >= 1, "{}", outcome.text);
    // The walkable area is the floor less the agent's radius all round:
    // 9 x 9 at most, and more than a quarter of the floor.
    let area = match outcome.field("walkable_area") {
        Some(Value::Float(area)) => *area,
        other => panic!("{other:?}"),
    };
    assert!(area > 25.0 && area <= 100.0, "area {area}");
    let bounds = outcome.field("bounds").expect("bounds");
    assert!(bounds.get("min").is_some() && bounds.get("max").is_some());
    let written = fs::read_to_string(dir.join("nav/floor.obj")).expect("obj");
    assert!(written.starts_with("# navigation mesh baked from floor.obj"));
    assert!(written.lines().any(|line| line.starts_with("v ")));
    assert!(written.lines().any(|line| line.starts_with("f ")));

    let defaults = go(
        &[
            "navmesh-bake",
            "--from",
            "floor.obj",
            "--out",
            "default.obj",
        ],
        &dir,
    )
    .expect("defaults");
    assert!(number(&defaults, "polygons") >= 1);
}

#[test]
fn navmesh_refusals_name_what_was_wrong() {
    let dir = scratch("navmesh-refusals");
    fs::write(dir.join("floor.obj"), FLOOR).expect("model");
    fs::write(dir.join("nothing.obj"), "# no geometry\n").expect("empty");
    let base = ["navmesh-bake", "--from", "floor.obj", "--out", "o.obj"];
    for (extra, expected) in [
        (vec!["--cell-size", "tiny"], "not a number"),
        (vec!["--cell-size", "0"], "above 0 and at most 1000"),
        (vec!["--agent-height", "5000"], "above 0 and at most 1000"),
        (vec!["--max-slope", "steep"], "whole degrees, 0 to 89"),
        (vec!["--max-slope", "90"], "whole degrees, 0 to 89"),
    ] {
        let mut words = base.to_vec();
        words.extend(extra.iter());
        let message = fail(&words, &dir);
        assert!(message.contains(expected), "{extra:?}: {message}");
    }
    let message = fail(
        &["navmesh-bake", "--from", "nothing.obj", "--out", "o.obj"],
        &dir,
    );
    assert!(message.contains("nothing.obj"), "{message}");
    let message = fail(
        &["navmesh-bake", "--from", "none.obj", "--out", "o.obj"],
        &dir,
    );
    assert!(message.contains("cannot read"), "{message}");
    // A grid finer than the baker will voxelise is refused by the baker.
    let message = fail(
        &[
            "navmesh-bake",
            "--from",
            "floor.obj",
            "--out",
            "o.obj",
            "--cell-size",
            "0.001",
            "--cell-height",
            "0.001",
        ],
        &dir,
    );
    assert!(message.contains("the baker refused it"), "{message}");
    assert!(!dir.join("o.obj").exists());
}

/// A mono 8-bit WAV of eight frames at 8000 Hz, with a loop and two cue
/// points.
fn wav() -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, id: [u8; 4], body: &[u8]) {
        out.extend_from_slice(&id);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
    }
    let mut format = Vec::new();
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&8000_u32.to_le_bytes());
    format.extend_from_slice(&8000_u32.to_le_bytes());
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&8_u16.to_le_bytes());
    let mut smpl = vec![0_u8; 28];
    smpl.extend_from_slice(&1_u32.to_le_bytes());
    smpl.extend_from_slice(&[0; 4]);
    for value in [0_u32, 0, 2, 5, 0, 0] {
        smpl.extend_from_slice(&value.to_le_bytes());
    }
    let mut cue = Vec::new();
    cue.extend_from_slice(&2_u32.to_le_bytes());
    for (id, position) in [(1_u32, 1_u32), (2, 6)] {
        cue.extend_from_slice(&id.to_le_bytes());
        cue.extend_from_slice(&position.to_le_bytes());
        cue.extend_from_slice(b"data");
        cue.extend_from_slice(&0_u32.to_le_bytes());
        cue.extend_from_slice(&0_u32.to_le_bytes());
        cue.extend_from_slice(&position.to_le_bytes());
    }
    let mut body = b"WAVE".to_vec();
    chunk(&mut body, *b"fmt ", &format);
    chunk(
        &mut body,
        *b"data",
        &[128, 140, 150, 140, 128, 110, 100, 110],
    );
    chunk(&mut body, *b"smpl", &smpl);
    chunk(&mut body, *b"cue ", &cue);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    file
}

#[test]
fn audio_facts_come_from_the_header() {
    let dir = scratch("audio");
    fs::write(dir.join("a.wav"), wav()).expect("wav");
    let outcome = go(&["audio-info", "--from", "a.wav"], &dir).expect("facts");
    assert_eq!(number(&outcome, "channels"), 1);
    assert_eq!(number(&outcome, "sample_rate"), 8000);
    assert_eq!(number(&outcome, "frames"), 8);
    assert!(
        matches!(outcome.field("seconds"), Some(Value::Float(s)) if (s - 0.001).abs() < 1e-9),
        "{:?}",
        outcome.field("seconds")
    );
    assert_eq!(
        outcome.field("loop"),
        Some(&Value::Array(vec![Value::Number(2), Value::Number(6)]))
    );
    assert_eq!(number(&outcome, "markers"), 2);
    assert!(outcome.text.contains("1 channel,"), "{}", outcome.text);
    assert!(outcome.text.contains("loop 2..6"), "{}", outcome.text);
    assert!(outcome.text.contains("2 markers"), "{}", outcome.text);

    let message = fail(&["audio-info", "--from", "missing.wav"], &dir);
    assert!(message.contains("cannot read"), "{message}");
    fs::write(dir.join("bad.wav"), b"RIFF....WAVE").expect("bad");
    let message = fail(&["audio-info", "--from", "bad.wav"], &dir);
    assert!(message.contains("bad.wav"), "{message}");
}

#[test]
fn a_model_is_imported_cooked_or_as_a_mesh_blob() {
    let dir = scratch("import");
    fs::write(dir.join("floor.obj"), FLOOR).expect("model");

    let cooked =
        tasks::media::import_model(&dir.join("floor.obj"), &dir.join("out/floor.cooked"), true)
            .expect("cooked");
    assert_eq!(text(&cooked, "output"), "cooked");
    assert_eq!(text(&cooked, "format"), "obj");
    assert_eq!(number(&cooked, "triangles"), 2);
    assert_eq!(number(&cooked, "meshes"), 1);
    assert!(cooked.text.contains("a cooked model"), "{}", cooked.text);

    let blob = tasks::media::import_model(&dir.join("floor.obj"), &dir.join("floor.blob"), false)
        .expect("blob");
    assert_eq!(text(&blob, "output"), "mesh-blob");
    assert_eq!(number(&blob, "triangles"), 2);
    assert!(blob.text.contains("a mesh blob"), "{}", blob.text);

    // Both read back by what they are.
    let info = go(&["asset-info", "--from", "out/floor.cooked"], &dir).expect("cooked facts");
    assert_eq!(text(&info, "file_format"), "cooked");
    assert_eq!(number(&info, "meshes"), 1);
    assert!(info.text.contains("a cooked model"), "{}", info.text);
    let info = go(&["asset-info", "--from", "floor.blob"], &dir).expect("blob facts");
    assert_eq!(text(&info, "kind"), "model");
    assert_eq!(number(&info, "triangles"), 2);

    let same = tasks::media::import_model(&dir.join("floor.obj"), &dir.join("floor.obj"), true)
        .expect_err("same file");
    assert!(same.0.contains("same file"), "{same}");
    let missing =
        tasks::media::import_model(&dir.join("none.obj"), &dir.join("x"), true).expect_err("gone");
    assert!(missing.0.contains("cannot read"), "{missing}");
    fs::write(dir.join("bad.obj"), b"solid broken\nfacet\n").expect("bad");
    let refused = tasks::media::import_model(&dir.join("bad.obj"), &dir.join("x"), true)
        .expect_err("refused");
    assert!(refused.0.contains("bad.obj"), "{refused}");
    let refused = tasks::media::import_model(&dir.join("bad.obj"), &dir.join("x"), false)
        .expect_err("refused");
    assert!(refused.0.contains("bad.obj"), "{refused}");
    fs::write(dir.join("m.mtl"), "newmtl red\nKd 1 0 0\n").expect("mtl");
    let surfaces = tasks::media::import_model(&dir.join("m.mtl"), &dir.join("x"), false)
        .expect_err("no shape");
    assert!(surfaces.0.contains("describes surfaces"), "{surfaces}");
}

#[test]
fn files_are_identified_by_their_content() {
    let dir = scratch("asset-info");
    fs::write(dir.join("p.png"), png(4, 3)).expect("png");
    fs::write(dir.join("s.wav"), wav()).expect("wav");
    fs::write(dir.join("o.ogg"), b"OggS\0\x02rest of an ogg page").expect("ogg");
    fs::write(dir.join("m.mtl"), "newmtl red\nKd 1 0 0\n").expect("mtl");
    fs::write(dir.join("f.ttf"), font()).expect("font");
    fs::write(dir.join("floor.obj"), FLOOR).expect("obj");
    fs::write(dir.join("junk.bin"), b"hello, this is not any format").expect("junk");

    let info = go(&["asset-info", "--from", "p.png"], &dir).expect("png");
    assert_eq!(text(&info, "kind"), "image");
    assert_eq!(number(&info, "width"), 4);
    assert_eq!(
        number(&info, "bytes"),
        i64::try_from(fs::metadata(dir.join("p.png")).expect("meta").len()).expect("small")
    );
    assert!(text(&info, "path").ends_with("p.png"));

    let info = go(&["asset-info", "--from", "s.wav"], &dir).expect("wav");
    assert_eq!(text(&info, "kind"), "audio");
    assert_eq!(text(&info, "file_format"), "wav");

    let info = go(&["asset-info", "--from", "o.ogg"], &dir).expect("ogg");
    assert_eq!(text(&info, "file_format"), "ogg");
    assert!(info.text.contains("Ogg container"), "{}", info.text);

    let info = go(&["asset-info", "--from", "m.mtl"], &dir).expect("mtl");
    assert_eq!(text(&info, "kind"), "unknown");
    assert!(
        info.text.contains("not a format renew reads"),
        "{}",
        info.text
    );

    let info = go(&["asset-info", "--from", "f.ttf"], &dir).expect("font");
    assert_eq!(text(&info, "kind"), "font");
    assert_eq!(number(&info, "glyphs"), 4);
    assert_eq!(number(&info, "units_per_em"), 1000);
    assert!(info.text.contains("a font"), "{}", info.text);

    let info = go(&["asset-info", "--from", "floor.obj"], &dir).expect("obj");
    assert_eq!(text(&info, "file_format"), "obj");
    assert_eq!(number(&info, "triangles"), 2);

    let message = fail(&["asset-info", "--from", "junk.bin"], &dir);
    assert!(message.contains("refused"), "{message}");
    let message = fail(&["asset-info", "--from", "missing"], &dir);
    assert!(message.contains("cannot read"), "{message}");
}

#[test]
fn packs_are_built_and_recognised_in_both_formats() {
    let dir = scratch("packs");
    fs::create_dir_all(dir.join("content/sub")).expect("dirs");
    fs::write(
        dir.join("content/a.txt"),
        "alpha alpha alpha alpha alpha alpha",
    )
    .expect("a");
    fs::write(dir.join("content/sub/b.bin"), vec![7_u8; 400]).expect("b");

    for codec in ["lz4", "rle", "none"] {
        let out = dir.join(format!("{codec}.pack"));
        let built = tasks::media::build_pack(&dir.join("content"), &out, codec)
            .unwrap_or_else(|error| panic!("{codec}: {error}"));
        assert_eq!(number(&built, "entries"), 2, "{codec}");
        assert_eq!(text(&built, "codec"), codec);
        assert!(built.text.contains("packed 2 entries"), "{}", built.text);
        let info = go(&["asset-info", "--from", &format!("{codec}.pack")], &dir).expect("facts");
        assert_eq!(text(&info, "file_format"), "indexed-pack", "{codec}");
        assert_eq!(number(&info, "entries"), 2);
        assert_eq!(number(&info, "raw_bytes"), 435, "{codec}");
        if codec == "lz4" {
            assert!(
                number(&info, "stored_bytes") < 435,
                "lz4 shrinks repeated bytes"
            );
        }
    }

    // The first pack format, which the asset-pack subcommand still writes.
    let mut builder = renew_asset::PackBuilder::new();
    builder.insert("x.txt", b"hello").expect("insert");
    fs::write(dir.join("old.pack"), builder.finish().expect("pack")).expect("write");
    let info = go(&["asset-info", "--from", "old.pack"], &dir).expect("old pack");
    assert_eq!(text(&info, "file_format"), "pack");
    assert_eq!(number(&info, "entries"), 1);

    let message = tasks::media::write_pack(&dir.join("content"), &dir.join("x"), "zip")
        .expect_err("unknown codec");
    assert!(
        message.0.contains("the codecs are none, rle and lz4"),
        "{message}"
    );
    let message = tasks::media::write_pack(&dir.join("content/a.txt"), &dir.join("x"), "lz4")
        .expect_err("not a directory");
    assert!(message.0.contains("is not a directory"), "{message}");
}

/// A workspace the tool takes for an engine checkout, with documented
/// crates.
fn engine(dir: &Path) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    let krate = |relative: &str, name: &str, body: &str, readme: Option<&str>, extra: &str| {
        let root = dir.join(relative);
        fs::create_dir_all(root.join("src")).expect("crate dirs");
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\ndescription = \"Describes {name}.\"\n\n\
                 [package.metadata.renew]\npurpose = \"Purpose of {name}.\"\n\
                 maturity = \"bootstrap\"\nsimulation = true\n\n[features]\n\
                 default = []\nfast = []\n{extra}"
            ),
        )
        .expect("manifest");
        fs::write(root.join("src/lib.rs"), body).expect("lib");
        if let Some(readme) = readme {
            fs::write(root.join("README.md"), readme).expect("readme");
        }
    };
    krate(
        "crates/alpha",
        "renew-alpha",
        "/// Adds the widgets together.\npub fn add_widgets() {\n}\n\n\
         /// A wobbling widget.\n#[derive(Debug)]\npub struct Widget;\n\n\
         pub const LIMIT: u32 = 3;\n\n\
         fn private() {}\n\n#[cfg(test)]\nmod tests {\n    pub fn hidden_in_tests() {}\n}\n",
        Some("# renew-alpha\n\n## Widgets\n\nWidgets wobble predictably.\n"),
        "",
    );
    // A crate nested one level down, as `crates/core/*` is.
    krate(
        "crates/core/beta",
        "renew-beta",
        "pub fn beta_entry() {}\n",
        None,
        "",
    );
    // A crate with more public items than a summary keeps.
    let mut many = String::new();
    for index in 0..1600 {
        writeln!(many, "pub fn item_{index}() {{}}").expect("a string takes text");
    }
    krate("crates/gamma", "renew-gamma", &many, Some("# gamma\n"), "");
    // A directory with no manifest is skipped, as is a manifest with no package.
    fs::create_dir_all(dir.join("crates/not-a-crate/src")).expect("dirs");
    fs::create_dir_all(dir.join("crates/virtual")).expect("dirs");
    fs::write(dir.join("crates/virtual/Cargo.toml"), "[workspace]\n").expect("virtual");
}

fn with_engine(dir: &Path) -> Context {
    Context {
        cwd: dir.to_path_buf(),
        limits: Limits::default(),
        engine: Some(dir.to_path_buf()),
    }
}

fn doc(words: &[&str], dir: &Path) -> Result<Outcome, TaskError> {
    tasks::run(&parse(words), &with_engine(dir), &mut Quiet)
}

#[test]
fn the_crate_list_reads_every_manifest() {
    let dir = scratch("doc-list");
    engine(&dir);
    let outcome = doc(&["doc"], &dir).expect("listed");
    assert_eq!(number(&outcome, "count"), 3);
    let crates = outcome
        .field("crates")
        .and_then(Value::as_array)
        .expect("crates");
    let names: Vec<&str> = crates
        .iter()
        .filter_map(|krate| krate.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, ["renew-alpha", "renew-beta", "renew-gamma"]);
    assert_eq!(
        crates[0].get("features"),
        Some(&Value::Array(vec![Value::String("fast".to_string())]))
    );
    assert_eq!(crates[0].get("simulation"), Some(&Value::Bool(true)));
    assert!(
        outcome.text.contains("Purpose of renew-alpha.") && outcome.text.contains("[simulation]"),
        "{}",
        outcome.text
    );
}

#[test]
fn one_crate_prints_its_readme_and_api() {
    let dir = scratch("doc-crate");
    engine(&dir);
    for name in ["alpha", "renew-alpha", "renew_alpha"] {
        let outcome = doc(&["doc", name], &dir).unwrap_or_else(|error| panic!("{name}: {error}"));
        let api = text(&outcome, "api");
        assert!(
            api.contains("- `pub fn add_widgets()` — Adds the widgets together."),
            "{api}"
        );
        assert!(
            api.contains("- `pub struct Widget` — A wobbling widget."),
            "{api}"
        );
        assert!(
            api.contains("- `pub const LIMIT: u32 = 3;`") || api.contains("`pub const LIMIT"),
            "{api}"
        );
        assert!(!api.contains("private"), "{api}");
        assert!(!api.contains("hidden_in_tests"), "{api}");
        assert!(text(&outcome, "readme").contains("Widgets wobble predictably."));
    }
    // A crate with no README says so.
    let beta = doc(&["doc", "beta"], &dir).expect("beta");
    assert!(
        text(&beta, "readme").contains("renew-beta has no README.md"),
        "{}",
        text(&beta, "readme")
    );
    // The summary stops at its cap and says so.
    let gamma = doc(&["doc", "gamma"], &dir).expect("gamma");
    assert!(text(&gamma, "api").contains("(cut at 1500 items)"));
    assert!(!text(&gamma, "api").contains("item_1500"));

    let error = doc(&["doc", "nonesuch"], &dir).expect_err("unknown");
    assert!(
        error.0.contains("no engine crate `nonesuch`")
            && error.0.contains("renew-alpha, renew-beta, renew-gamma"),
        "{error}"
    );
}

#[test]
fn documentation_search_finds_every_term_readme_first() {
    let dir = scratch("doc-search");
    engine(&dir);
    let outcome = doc(&["doc", "--search", "WIDGETS wobble"], &dir).expect("searched");
    let hits = outcome
        .field("hits")
        .and_then(Value::as_array)
        .expect("hits");
    assert_ne!(hits.len(), 0);
    assert_eq!(
        hits[0].get("source").and_then(Value::as_str),
        Some("readme"),
        "README hits come first: {hits:?}"
    );
    assert_eq!(
        hits[0].get("section").and_then(Value::as_str),
        Some("Widgets")
    );
    assert!(outcome.text.ends_with(&format!("{} matches\n", hits.len())));

    let api = doc(&["doc", "--search", "add_widgets"], &dir).expect("api search");
    let hits = api.field("hits").and_then(Value::as_array).expect("hits");
    assert!(
        hits.iter().all(
            |hit| hit.get("crate").and_then(Value::as_str) == Some("renew-alpha")
                && hit.get("source").and_then(Value::as_str) == Some("api")
        ),
        "{hits:?}"
    );

    // Hits are capped.
    let capped = doc(&["doc", "--search", "pub fn"], &dir).expect("many");
    assert_eq!(
        capped
            .field("hits")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(60)
    );
    let none = doc(&["doc", "--search", "zzzz-nothing-matches"], &dir).expect("none");
    assert!(none.text.contains("0 matches"), "{}", none.text);

    for (words, expected) in [
        (vec!["doc", "--search", "   "], "at least one term"),
        (vec!["doc", "alpha", "--search", "x"], "not both"),
    ] {
        let error = doc(&words, &dir).expect_err("refused");
        assert!(error.0.contains(expected), "{words:?}: {error}");
    }
}

#[test]
fn documentation_needs_an_engine_checkout() {
    let dir = scratch("doc-no-engine");
    let context = Context {
        cwd: dir.clone(),
        limits: Limits::default(),
        engine: Some(dir.join("elsewhere")),
    };
    let error = tasks::run(&parse(&["doc"]), &context, &mut Quiet).expect_err("no engine");
    assert!(error.0.contains("no engine checkout was found"), "{error}");
}

#[test]
fn the_engine_is_found_above_beside_or_where_the_tool_was_built() {
    use renew_cli::tasks::project::{engine_root, is_engine, strip_verbatim};
    let dir = scratch("engine-root");
    // Beside: a `renew` directory under the working directory.
    fs::create_dir_all(dir.join("work/renew")).expect("dirs");
    engine(&dir.join("work/renew"));
    let found = engine_root(&Context {
        cwd: dir.join("work"),
        limits: Limits::default(),
        engine: None,
    })
    .expect("beside");
    assert_eq!(found, dir.join("work/renew"));
    // Above: the working directory is inside a checkout.
    let found = engine_root(&Context {
        cwd: dir.join("work/renew/crates/alpha"),
        limits: Limits::default(),
        engine: None,
    })
    .expect("above");
    assert_eq!(found, dir.join("work/renew"));
    // Neither: the checkout the tool was built from.
    let elsewhere = scratch("engine-root-none");
    let found = engine_root(&Context {
        cwd: elsewhere,
        limits: Limits::default(),
        engine: None,
    });
    assert!(found.as_deref().is_some_and(is_engine), "{found:?}");
    // An explicit engine that is not one is refused rather than searched for.
    assert_eq!(
        engine_root(&Context {
            cwd: dir.clone(),
            limits: Limits::default(),
            engine: Some(dir.join("work")),
        }),
        None
    );
    assert_eq!(
        strip_verbatim(PathBuf::from(r"\\?\C:\games\x")),
        PathBuf::from(r"C:\games\x")
    );
    assert_eq!(
        strip_verbatim(PathBuf::from(r"\\?\UNC\host\share")),
        PathBuf::from(r"\\?\UNC\host\share")
    );
    assert_eq!(strip_verbatim(PathBuf::from("/a/b")), PathBuf::from("/a/b"));
}

#[test]
fn templates_are_listed_with_their_summaries() {
    let outcome =
        tasks::run(&parse(&["templates"]), &context(Path::new(".")), &mut Quiet).expect("listed");
    let templates = outcome
        .field("templates")
        .and_then(Value::as_array)
        .expect("templates");
    let names: Vec<&str> = templates
        .iter()
        .filter_map(|template| template.get("name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, ["3d", "2d", "ui", "headless"]);
    for name in names {
        assert!(outcome.text.contains(name), "{}", outcome.text);
    }
    assert!(outcome.text.lines().all(|line| line.len() > 20));
}

#[test]
fn a_subcommand_this_module_does_not_own_is_refused() {
    let error = tasks::run(&parse(&["doctor"]), &context(Path::new(".")), &mut Quiet)
        .expect_err("not a task");
    assert!(
        error
            .0
            .contains("is not one of the project and asset subcommands"),
        "{error}"
    );
}

#[test]
fn the_context_resolves_paths_and_the_defaults_are_bounded() {
    let context = Context::from_environment().expect("a working directory");
    assert!(context.cwd.is_absolute());
    assert!(context.path("relative/x").starts_with(&context.cwd));
    let absolute = std::env::temp_dir();
    assert_eq!(context.path(&absolute.display().to_string()), absolute);
    let limits = Limits::default();
    assert_eq!(limits.timeout, Duration::from_mins(15));
    assert!(!limits.offline);
    let error = TaskError::new("it broke");
    assert_eq!(error.to_string(), "it broke");
}

#[test]
fn the_stderr_observer_reports_only_when_enabled() {
    // Progress goes to the standard error stream; what can be checked here
    // is that neither mode disturbs the caller.
    let mut loud = tasks::StderrObserver::new(true);
    loud.progress("a progress line");
    assert!(!loud.cancelled());
    let mut quiet = tasks::StderrObserver::new(false);
    quiet.progress("never shown");
    assert!(!quiet.cancelled());
    assert!(!Quiet.cancelled());
}

#[test]
fn the_lz4_codec_round_trips_and_names_itself() {
    use renew_asset::PackCodec;
    let codec = tasks::Lz4Codec;
    assert_eq!(codec.id(), u32::from_le_bytes(*b"LZ4B"));
    let raw: Vec<u8> = b"abcabcabcabcabcabcabcabc".repeat(20);
    let packed = codec.compress(&raw).expect("compresses");
    assert!(packed.len() < raw.len());
    assert_eq!(codec.decompress(&packed, raw.len()).expect("expands"), raw);
    assert_eq!(
        codec.decompress(&[0xff, 0xff, 0xff], raw.len()),
        None,
        "damaged data is refused, not guessed at"
    );
}

/// A command that runs `windows` under `cmd` or `unix` under `sh`.
fn shell(windows: &str, unix: &str) -> Command {
    if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/C", windows]);
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-c", unix]);
        command
    }
}

/// A child that does nothing for thirty seconds, with no children of its own.
fn waiting() -> Command {
    if cfg!(windows) {
        let mut command = Command::new("ping");
        command.args(["-n", "30", "127.0.0.1"]);
        command
    } else {
        let mut command = Command::new("sleep");
        command.arg("30");
        command
    }
}

#[derive(Default)]
struct Watcher {
    progress: Vec<String>,
    cancel_after: Option<usize>,
}

impl Observer for Watcher {
    fn progress(&mut self, message: &str) {
        self.progress.push(message.to_string());
    }
    fn cancelled(&self) -> bool {
        self.cancel_after
            .is_some_and(|after| self.progress.len() >= after)
    }
}

#[test]
fn a_child_past_its_deadline_is_killed() {
    let limits = Limits {
        timeout: Duration::from_millis(300),
        ..Limits::default()
    };
    let started = std::time::Instant::now();
    let captured =
        process::run(&mut waiting(), &limits, &mut Quiet, &mut |_, _| {}).expect("starts");
    assert!(captured.timed_out);
    assert!(!captured.success());
    assert_eq!(captured.code, None);
    assert!(
        captured.ending().starts_with("killed after"),
        "{}",
        captured.ending()
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the child was waited out"
    );
}

#[test]
fn a_cancelled_child_is_killed_and_progress_lines_are_forwarded() {
    // The child prints a cargo-style status line, then waits; the observer
    // cancels once it has seen that line.
    let mut watcher = Watcher {
        cancel_after: Some(1),
        ..Watcher::default()
    };
    let mut seen = Vec::new();
    let captured = process::run(
        &mut shell(
            "echo    Compiling thing v1 1>&2 & ping -n 30 127.0.0.1 >nul",
            "echo '   Compiling thing v1' >&2; sleep 30",
        ),
        &Limits::default(),
        &mut watcher,
        &mut |stream, line| seen.push((stream, line.to_string())),
    )
    .expect("starts");
    assert!(captured.cancelled);
    assert_eq!(captured.code, None);
    assert_eq!(captured.ending(), "cancelled");
    assert_eq!(watcher.progress, ["Compiling thing v1"]);
    assert!(
        seen.iter()
            .any(|(stream, line)| *stream == Stream::Err && line.contains("Compiling thing")),
        "{seen:?}"
    );
    assert!(captured.stderr.contains("Compiling thing"));
}

#[test]
fn a_child_that_exits_reports_its_code_and_both_streams() {
    let captured = process::run(
        &mut shell(
            "echo out& echo err 1>&2& exit 4",
            "echo out; echo err >&2; exit 4",
        ),
        &Limits::default(),
        &mut Quiet,
        &mut |_, _| {},
    )
    .expect("starts");
    assert!(!captured.success());
    assert_eq!(captured.code, Some(4));
    assert_eq!(captured.ending(), "exited with code 4");
    assert!(captured.stdout.contains("out"));
    assert!(captured.stderr.contains("err"));
    assert!(!captured.timed_out && !captured.cancelled);
}

#[test]
fn a_last_line_without_a_newline_is_kept() {
    let captured = process::run(
        &mut shell(
            "<nul set /p =tail-without-newline& exit /b 0",
            "printf tail-without-newline",
        ),
        &Limits::default(),
        &mut Quiet,
        &mut |_, _| {},
    )
    .expect("starts");
    assert!(captured.success(), "{captured:?}");
    assert!(
        captured.stdout.contains("tail-without-newline"),
        "{captured:?}"
    );
}

#[test]
fn a_line_longer_than_the_cap_is_cut_and_counted() {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-Command", "Write-Output ('a' * 300000)"]);
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-c", "printf '%300000s' '' | tr ' ' a; echo"]);
        command
    };
    let captured =
        process::run(&mut command, &Limits::default(), &mut Quiet, &mut |_, _| {}).expect("starts");
    assert!(captured.success(), "{captured:?}");
    assert!(
        captured.dropped_bytes >= 300_000 - 256 * 1024,
        "{}",
        captured.dropped_bytes
    );
    assert!(captured.stdout.len() <= 256 * 1024 + 2);
    assert!(captured.stdout.len() > 200_000, "{}", captured.stdout.len());
}

#[test]
fn an_ending_without_an_exit_code_is_described() {
    let captured = process::Captured::default();
    assert_eq!(captured.ending(), "ended without an exit code");
    assert!(!captured.success());
}

#[test]
fn a_single_channel_image_has_no_second_channel_for_bc5() {
    let dir = scratch("texture-bc5");
    let gray = Image::from_raw(4, 4, PixelFormat::R8, false, vec![90; 16]).expect("gray");
    fs::write(
        dir.join("gray.png"),
        renew_image::encode_png(&gray).expect("png"),
    )
    .expect("input");
    let message = fail(
        &[
            "texture",
            "--from",
            "gray.png",
            "--out",
            "o.dds",
            "--compress",
            "bc5",
        ],
        &dir,
    );
    assert!(message.contains("gray.png"), "{message}");
    // The one channel is what BC4 stores.
    let outcome = go(
        &[
            "texture",
            "--from",
            "gray.png",
            "--out",
            "o.dds",
            "--compress",
            "bc4",
        ],
        &dir,
    )
    .expect("bc4");
    assert_eq!(text(&outcome, "format"), "Bc4");
}

#[test]
fn files_that_cannot_be_read_or_written_are_reported_as_such() {
    let dir = scratch("io-failures");
    fs::write(dir.join("in.png"), png(4, 4)).expect("input");
    fs::create_dir_all(dir.join("a-directory")).expect("dir");
    fs::write(dir.join("a-file"), "x").expect("file");

    // A directory is not a file that can be read.
    let message = fail(
        &["texture", "--from", "a-directory", "--out", "o.png"],
        &dir,
    );
    assert!(message.contains("cannot read"), "{message}");
    // The output's directory cannot be made where a file is in the way.
    let message = fail(
        &["texture", "--from", "in.png", "--out", "a-file/o.png"],
        &dir,
    );
    assert!(message.contains("cannot create"), "{message}");
    // And a file where the output itself is a directory cannot be written.
    let message = fail(
        &["texture", "--from", "in.png", "--out", "a-directory"],
        &dir,
    );
    assert!(
        message.contains("cannot write") || message.contains("not a format"),
        "{message}"
    );

    // A table that cannot be written fails the atlas after the picture.
    fs::create_dir_all(dir.join("sprites")).expect("dir");
    fs::write(dir.join("sprites/a.png"), png(2, 2)).expect("sprite");
    let message = fail(
        &[
            "atlas",
            "--from",
            "sprites",
            "--out",
            "atlas.png",
            "--table",
            "a-directory",
        ],
        &dir,
    );
    assert!(message.contains("cannot write"), "{message}");

    // A font larger than the reader will take is refused before it is read.
    let big = fs::File::create(dir.join("huge.ttf")).expect("file");
    big.set_len((256 << 20) + 1).expect("a sparse file");
    drop(big);
    let message = fail(&["font-bake", "--from", "huge.ttf", "--out", "o.png"], &dir);
    assert!(
        message.contains("more than the 268435456 this reads"),
        "{message}"
    );
}

/// A glTF document whose geometry lives in a file beside it.
fn gltf_with_a_buffer_file(dir: &Path, extra: &str) -> PathBuf {
    let mut bytes = Vec::new();
    for value in [0.0_f32, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 4.0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    fs::write(dir.join("geometry.bin"), bytes).expect("buffer file");
    let path = dir.join("scene.gltf");
    fs::write(
        &path,
        format!(
            r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],
"nodes":[{{"mesh":0}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}{extra}]}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[4,0,4]}}],
"buffers":[{{"byteLength":36,"uri":"geometry.bin"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}]}}"#
        ),
    )
    .expect("gltf");
    path
}

#[test]
fn files_a_model_names_beside_itself_are_read_from_its_folder() {
    let dir = scratch("external-buffer");
    let model = gltf_with_a_buffer_file(&dir, "");
    let imported = tasks::media::import_model(&model, &dir.join("out.model"), true)
        .expect("the buffer file is found");
    assert_eq!(number(&imported, "triangles"), 1);
    // The same document with its buffer missing is refused, naming the model.
    fs::remove_file(dir.join("geometry.bin")).expect("remove");
    let error = tasks::media::import_model(&model, &dir.join("out2.model"), true)
        .expect_err("the buffer is gone");
    assert!(error.0.contains("scene.gltf"), "{error}");

    // The navigation baker finds it the same way: a 4 x 4 triangle is
    // walkable ground for a small agent.
    let model = gltf_with_a_buffer_file(&dir, "");
    let outcome = go(
        &[
            "navmesh-bake",
            "--from",
            "scene.gltf",
            "--out",
            "nav.obj",
            "--cell-size",
            "0.25",
            "--agent-radius",
            "0.25",
            "--max-climb",
            "0.25",
        ],
        &dir,
    )
    .expect("baked");
    assert_eq!(number(&outcome, "triangles"), 1);
    assert!(model.is_file());
}

#[test]
fn what_an_importer_left_out_is_reported_as_notes() {
    let dir = scratch("import-notes");
    // A second primitive with no positions is skipped, and says so.
    let model = gltf_with_a_buffer_file(&dir, r#",{"attributes":{}}"#);
    let outcome =
        tasks::media::import_model(&model, &dir.join("out.model"), true).expect("imported");
    let notes = outcome
        .field("notes")
        .and_then(Value::as_array)
        .expect("notes");
    assert!(
        notes.iter().any(|note| note
            .as_str()
            .is_some_and(|text| text.contains("without POSITION"))),
        "{notes:?}"
    );
}

#[test]
fn ground_smaller_than_the_agent_bakes_to_nothing() {
    let dir = scratch("navmesh-nothing");
    fs::write(dir.join("tri.obj"), "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").expect("model");
    let outcome = go(
        &[
            "navmesh-bake",
            "--from",
            "tri.obj",
            "--out",
            "o.obj",
            "--agent-radius",
            "0.5",
        ],
        &dir,
    )
    .expect("baked");
    assert_eq!(number(&outcome, "polygons"), 0);
    assert_eq!(number(&outcome, "vertices"), 0);
    assert_eq!(outcome.field("bounds"), Some(&Value::Null));
    assert!(
        outcome.text.contains("baked 0 polygons"),
        "{}",
        outcome.text
    );
}

/// A workspace that is an engine whose crates exercise the summary's
/// corners.
fn odd_engine(dir: &Path) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    // No purpose in the metadata: the description stands in for it. Its
    // sources sit in nested directories beside non-Rust files, one Rust
    // file is not text, one declares nothing public, and one doc comment
    // runs to two lines.
    let root = dir.join("crates/odd");
    fs::create_dir_all(root.join("src/inner")).expect("dirs");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"renew-odd\"\ndescription = \"The odd crate.\"\n",
    )
    .expect("manifest");
    fs::write(
        root.join("src/lib.rs"),
        "/// First line.\n/// Second line.\npub fn two_line_doc() {\n}\n",
    )
    .expect("lib");
    fs::write(root.join("src/inner/deeper.rs"), "pub struct Deep;\n").expect("deeper");
    fs::write(root.join("src/inner/notes.txt"), "pub fn not_rust() {}\n").expect("notes");
    fs::write(root.join("src/private.rs"), "fn nothing_public() {}\n").expect("private");
    fs::write(root.join("src/binary.rs"), [0xff_u8, 0xfe, 0x00, 0x9f]).expect("binary");
    // No sources at all.
    let bare = dir.join("crates/bare");
    fs::create_dir_all(&bare).expect("dirs");
    fs::write(
        bare.join("Cargo.toml"),
        "[package]\nname = \"renew-bare\"\ndescription = \"No sources.\"\n",
    )
    .expect("manifest");
}

#[test]
fn the_api_summary_walks_nested_sources_and_skips_what_it_cannot_read() {
    let dir = scratch("doc-odd");
    odd_engine(&dir);
    let listed = doc(&["doc"], &dir).expect("listed");
    assert!(
        listed.text.contains("The odd crate."),
        "the description stands in for a missing purpose: {}",
        listed.text
    );
    let odd = doc(&["doc", "odd"], &dir).expect("odd");
    let api = text(&odd, "api");
    assert!(
        api.contains("- `pub fn two_line_doc()` — First line."),
        "only the first line of a doc comment is kept: {api}"
    );
    assert!(api.contains("## src/inner/deeper.rs"), "{api}");
    assert!(api.contains("pub struct Deep"), "{api}");
    assert!(
        !api.contains("not_rust") && !api.contains("nothing_public"),
        "{api}"
    );
    assert!(
        !api.contains("private.rs"),
        "a file with nothing public has no heading: {api}"
    );
    let bare = doc(&["doc", "bare"], &dir).expect("bare");
    assert_eq!(text(&bare, "api"), "# renew-bare API summary\n\n");
}

#[test]
fn an_engine_without_a_crates_directory_cannot_be_listed() {
    let dir = scratch("doc-no-crates");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    let error = doc(&["doc"], &dir).expect_err("no crates");
    assert!(error.0.contains("cannot read"), "{error}");
    let error = doc(&["doc", "--search", "anything"], &dir).expect_err("no crates");
    assert!(error.0.contains("cannot read"), "{error}");
}

#[cfg(unix)]
mod unix_only {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Whether the permission bits in this environment stop the owner from
    /// reading (they do not for the superuser).
    fn permissions_bind(dir: &Path) -> bool {
        let probe = dir.join("probe-dir");
        fs::create_dir_all(&probe).expect("probe");
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o000)).expect("chmod");
        let binds = fs::read_dir(&probe).is_err();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).expect("chmod");
        binds
    }

    #[test]
    fn a_directory_that_cannot_be_listed_is_named() {
        let dir = scratch("unreadable-directory");
        if !permissions_bind(&dir) {
            return;
        }
        fs::create_dir_all(dir.join("tree/closed")).expect("dirs");
        fs::write(dir.join("tree/a.png"), png(2, 2)).expect("png");
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o000))
            .expect("chmod");
        let message = fail(&["atlas", "--from", "tree", "--out", "a.png"], &dir);
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert!(
            message.contains("cannot read") && message.contains("closed"),
            "atlas: {message}"
        );
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o000))
            .expect("chmod");
        let packed = tasks::media::write_pack(&dir.join("tree"), &dir.join("x.pack"), "lz4");
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let message = packed.expect_err("cannot list").0;
        assert!(
            message.contains("cannot read") && message.contains("closed"),
            "{message}"
        );
    }

    #[test]
    fn more_images_than_an_atlas_holds_are_refused_before_any_is_read() {
        let dir = scratch("too-many-images");
        let sprites = dir.join("sprites");
        fs::create_dir_all(&sprites).expect("dir");
        for index in 0..=65_536_u32 {
            fs::write(sprites.join(format!("{index}.png")), b"").expect("an empty file");
        }
        let message = fail(&["atlas", "--from", "sprites", "--out", "a.png"], &dir);
        assert!(message.contains("more than 65536 images"), "{message}");
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "macOS caps a whole path at 1024 bytes, so no file there carries a name longer than a pack allows"
    )]
    fn a_name_longer_than_a_pack_allows_is_refused_naming_the_file() {
        let dir = scratch("long-names");
        let mut deep = dir.join("tree");
        for _ in 0..5 {
            deep = deep.join("d".repeat(250));
        }
        fs::create_dir_all(&deep).expect("deep dirs");
        fs::write(deep.join("file.bin"), b"x").expect("file");
        let message = tasks::media::write_pack(&dir.join("tree"), &dir.join("x.pack"), "none")
            .expect_err("name too long");
        assert!(message.0.contains("file.bin"), "{message}");
    }
}

#[test]
fn an_atlas_needs_no_table() {
    let dir = scratch("atlas-no-table");
    fs::create_dir_all(dir.join("sprites")).expect("dir");
    fs::write(dir.join("sprites/a.png"), png(3, 3)).expect("sprite");
    let outcome = go(&["atlas", "--from", "sprites", "--out", "atlas.png"], &dir).expect("packed");
    assert!(outcome.text.contains("packed 1 images"), "{}", outcome.text);
    assert!(dir.join("atlas.png").is_file());
    assert_eq!(
        fs::read_dir(&dir).expect("listing").count(),
        2,
        "only the atlas was written"
    );
}

#[test]
fn something_that_outlives_its_parent_does_not_hold_the_caller_forever() {
    // The child prints a line and exits, leaving a background process that
    // keeps the output pipes open and writes later. The runner stops
    // waiting a moment after the child is gone, and keeps what it saw.
    let started = std::time::Instant::now();
    let captured = process::run(
        &mut shell(
            "echo early& start /B ping -n 5 127.0.0.1 >nul",
            "echo early; (sleep 3; echo late) &",
        ),
        &Limits::default(),
        &mut Quiet,
        &mut |_, _| {},
    )
    .expect("starts");
    assert!(captured.success(), "{captured:?}");
    assert!(captured.stdout.contains("early"), "{captured:?}");
    assert!(!captured.stdout.contains("late"), "{captured:?}");
    assert!(
        started.elapsed() < Duration::from_millis(3500),
        "waited {:?} for a background process",
        started.elapsed()
    );
    // Let the straggler write into the abandoned pipe; nothing may fail.
    std::thread::sleep(Duration::from_millis(1800));
}

#[test]
fn a_final_overlong_line_with_no_newline_is_cut_and_counted() {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("powershell");
        command.args([
            "-NoProfile",
            "-Command",
            "[Console]::Out.Write(('a' * 300000))",
        ]);
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 300000 /dev/zero | tr '\\0' a"]);
        command
    };
    let captured =
        process::run(&mut command, &Limits::default(), &mut Quiet, &mut |_, _| {}).expect("starts");
    assert!(captured.success(), "{captured:?}");
    assert!(
        captured.dropped_bytes >= 300_000 - 256 * 1024,
        "{}",
        captured.dropped_bytes
    );
    assert!(captured.stdout.len() > 200_000, "{}", captured.stdout.len());
}
