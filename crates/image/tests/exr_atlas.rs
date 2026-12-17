//! `OpenEXR` files of every channel shape and compression, and atlases that
//! have to grow.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::doc_markdown,
    clippy::redundant_guards,
    clippy::float_cmp,
    clippy::unreadable_literal,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::unnecessary_cast,
    clippy::items_after_statements,
    clippy::trivially_copy_pass_by_ref,
    clippy::precedence,
    clippy::manual_midpoint,
    clippy::manual_bit_width,
    clippy::assertions_on_constants
)]

use renew_image::atlas::{AtlasOptions, build_atlas, pack_rects};
use renew_image::{DecodeOptions, Error, Image, Limits, PixelFormat, decode, decode_with};

/// OpenEXR's byte predictor and split, forwards.
fn shuffle(data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = data.iter().step_by(2).copied().collect();
    out.extend(data.iter().skip(1).step_by(2));
    for i in (1..out.len()).rev() {
        out[i] = out[i].wrapping_sub(out[i - 1]).wrapping_add(128);
    }
    out
}

/// Literal-only run-length coding.
fn rle_literals(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for run in data.chunks(127) {
        out.push((-(run.len() as i8)) as u8);
        out.extend_from_slice(run);
    }
    out
}

struct Exr {
    channels: Vec<(&'static str, u32)>,
    compression: u8,
    width: i32,
    height: i32,
    version: u32,
    y_min: i32,
}

impl Exr {
    fn new(channels: &[(&'static str, u32)], compression: u8, width: i32, height: i32) -> Self {
        Self {
            channels: channels.to_vec(),
            compression,
            width,
            height,
            version: 2,
            y_min: 0,
        }
    }

    fn header(&self) -> Vec<u8> {
        let mut out = vec![0x76, 0x2F, 0x31, 0x01];
        out.extend_from_slice(&self.version.to_le_bytes());
        let mut attr = |name: &str, kind: &str, value: &[u8]| {
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.extend_from_slice(kind.as_bytes());
            out.push(0);
            out.extend_from_slice(&(value.len() as u32).to_le_bytes());
            out.extend_from_slice(value);
        };
        let mut list = Vec::new();
        for (name, kind) in &self.channels {
            list.extend_from_slice(name.as_bytes());
            list.push(0);
            list.extend_from_slice(&kind.to_le_bytes());
            list.extend_from_slice(&[0; 4]);
            list.extend_from_slice(&1u32.to_le_bytes());
            list.extend_from_slice(&1u32.to_le_bytes());
        }
        list.push(0);
        attr("channels", "chlist", &list);
        attr("compression", "compression", &[self.compression]);
        let mut window = Vec::new();
        for value in [0, self.y_min, self.width - 1, self.y_min + self.height - 1] {
            window.extend_from_slice(&(value as i32).to_le_bytes());
        }
        attr("dataWindow", "box2i", &window);
        attr("comment", "string", b"ignored");
        out.push(0);
        out
    }

    /// A whole file; `lines` holds the raw bytes of each scanline (every
    /// channel's samples, in the file's channel order).
    fn file(&self, lines: &[Vec<u8>]) -> Vec<u8> {
        let per_chunk = if self.compression == 3 { 16 } else { 1 };
        let mut out = self.header();
        let chunks: Vec<&[Vec<u8>]> = lines.chunks(per_chunk).collect();
        let table_at = out.len();
        out.resize(table_at + chunks.len() * 8, 0);
        for (index, chunk) in chunks.iter().enumerate() {
            let offset = out.len() as u64;
            out[table_at + index * 8..table_at + index * 8 + 8]
                .copy_from_slice(&offset.to_le_bytes());
            let raw: Vec<u8> = chunk.concat();
            let body = match self.compression {
                0 => raw,
                1 => rle_literals(&shuffle(&raw)),
                _ => renew_png::write::zlib_compress(&shuffle(&raw)),
            };
            out.extend_from_slice(&(self.y_min + (index * per_chunk) as i32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        out
    }
}

fn halves(values: &[f32]) -> Vec<u8> {
    // Exact for the small values used here.
    values
        .iter()
        .flat_map(|v| {
            let half: u16 = match *v {
                x if x == 0.0 => 0x0000,
                x if x == 0.5 => 0x3800,
                x if x == 1.0 => 0x3C00,
                x if x == 2.0 => 0x4000,
                _ => panic!("not a test value"),
            };
            half.to_le_bytes()
        })
        .collect()
}

#[test]
fn run_length_and_uncompressed_chunks_decode_the_same_picture() {
    let lines: Vec<Vec<u8>> = (0..3)
        .map(|y| {
            let mut line = halves(&[if y == 1 { 1.0 } else { 0.5 }, 2.0]);
            line.extend(halves(&[0.0, 0.5]));
            line
        })
        .collect();
    let channels = [("G", 1), ("R", 1)];
    let plain = decode(&Exr::new(&channels, 0, 2, 3).file(&lines)).unwrap();
    for compression in [1u8, 2, 3] {
        let image = decode(&Exr::new(&channels, compression, 2, 3).file(&lines)).unwrap();
        assert_eq!(image, plain, "compression {compression}");
    }
    assert_eq!(plain.pixel(0, 1)[1], 1.0);
    assert_eq!(plain.pixel(1, 0)[1], 2.0);
    assert_eq!(plain.pixel(1, 0)[0], 0.5);
    assert_eq!(plain.pixel(0, 0)[2], 0.0, "no B channel: black");
    assert_eq!(plain.pixel(0, 0)[3], 1.0, "no A channel: opaque");
}

#[test]
fn luminance_unsigned_integer_and_unrelated_channels() {
    // A luminance-only file fills red, green and blue.
    let grey = Exr::new(&[("Y", 1)], 0, 2, 1).file(&[halves(&[0.5, 1.0])]);
    let image = decode(&grey).unwrap();
    assert_eq!(image.pixel(1, 0), [1.0, 1.0, 1.0, 1.0]);
    // 32-bit unsigned samples are converted to float, and an unrelated
    // channel (depth) is skipped, with a layer prefix on the named ones.
    let mut line = 3u32.to_le_bytes().to_vec();
    line.extend(1.5f32.to_le_bytes());
    line.extend(halves(&[2.0]));
    let file = Exr::new(&[("Z", 2), ("diffuse.R", 0), ("A", 1)], 0, 1, 1).file(&[line]);
    let _ = file;
    let mut line = 1.5f32.to_le_bytes().to_vec();
    line.extend(3u32.to_le_bytes());
    line.extend(halves(&[0.5]));
    let file = Exr::new(&[("Z", 2), ("diffuse.R", 0), ("A", 1)], 0, 1, 1).file(&[line]);
    let image = decode(&file).unwrap();
    assert_eq!(image.pixel(0, 0), [3.0, 0.0, 0.0, 0.5]);
}

#[test]
fn exr_headers_and_chunk_tables_are_checked() {
    let lines: Vec<Vec<u8>> = (0..3).map(|_| halves(&[0.5, 0.5])).collect();
    let good = Exr::new(&[("R", 1)], 0, 2, 3);
    assert!(decode(&good.file(&lines)).is_ok());
    let mut old = Exr::new(&[("R", 1)], 0, 2, 3);
    old.version = 1;
    assert!(matches!(
        decode(&old.file(&lines)),
        Err(Error::Unsupported { .. })
    ));
    old.version = 2 | 0x200;
    assert!(matches!(
        decode(&old.file(&lines)),
        Err(Error::Unsupported { .. })
    ));
    // Only channels the format knows are colour: this file has none.
    let none = Exr::new(&[("Z", 1)], 0, 2, 3).file(&lines);
    assert!(matches!(decode(&none), Err(Error::Unsupported { .. })));
    // PIZ and the lossy methods are named; a method that does not exist is malformed.
    for (method, unsupported) in [(4u8, true), (6, true), (9, true), (10, false), (255, false)] {
        let file = Exr::new(&[("R", 1)], method, 2, 3).file(&lines);
        let result = decode(&file);
        assert!(
            if unsupported {
                matches!(result, Err(Error::Unsupported { .. }))
            } else {
                matches!(result, Err(Error::Malformed { .. }))
            },
            "method {method}"
        );
    }
    // Stored samples count against the byte limit, kept or not.
    let tight = DecodeOptions {
        limits: Limits {
            max_bytes: 16,
            ..Limits::default()
        },
        ..DecodeOptions::default()
    };
    let many =
        Exr::new(&[("R", 2), ("U", 2), ("V", 2), ("W", 2), ("X", 2)], 0, 1, 1).file(&[vec![0; 20]]);
    assert!(matches!(
        decode_with(&many, &tight),
        Err(Error::TooLarge { .. })
    ));
    // Chunk table faults: a line outside the window, off a chunk boundary,
    // and the same chunk twice.
    let file = Exr::new(&[("R", 1)], 3, 2, 20)
        .file(&(0..20).map(|_| halves(&[0.5, 0.5])).collect::<Vec<_>>());
    let table = good.header().len();
    let mut outside = file.clone();
    let first = u64::from_le_bytes(outside[table..table + 8].try_into().unwrap()) as usize;
    outside[first..first + 4].copy_from_slice(&(-1i32).to_le_bytes());
    assert!(matches!(decode(&outside), Err(Error::Malformed { .. })));
    let mut misaligned = file.clone();
    misaligned[first..first + 4].copy_from_slice(&3i32.to_le_bytes());
    assert!(matches!(decode(&misaligned), Err(Error::Malformed { .. })));
    let mut twice = file.clone();
    let second = twice[table..table + 8].to_vec();
    twice[table + 8..table + 16].copy_from_slice(&second);
    assert!(matches!(decode(&twice), Err(Error::Malformed { .. })));
    // Compressed data that does not inflate to what the lines need.
    let mut broken = Exr::new(&[("R", 1)], 2, 2, 1).file(&[halves(&[0.5, 0.5])]);
    let at = broken.len() - 6;
    broken[at] ^= 0xFF;
    assert!(decode(&broken).is_err());
}

// ---- Atlas ----------------------------------------------------------------

fn solid(width: u32, height: u32, value: u8) -> Image {
    Image::from_raw(
        width,
        height,
        PixelFormat::R8,
        false,
        vec![value; (width * height) as usize],
    )
    .unwrap()
}

#[test]
fn zero_sized_rectangles_take_no_room() {
    let placed = pack_rects(&[(0, 5), (3, 3), (4, 0)], 4, 4, 0).unwrap();
    assert_eq!((placed[0].width, placed[2].height), (0, 0));
    assert_eq!((placed[1].width, placed[1].height), (3, 3));
}

#[test]
fn an_atlas_grows_until_everything_fits() {
    // Three 5x5 squares want 75 pixels; a 9x9 first guess holds one per row.
    let squares = [solid(5, 5, 1), solid(5, 5, 2), solid(5, 5, 3)];
    let refs: Vec<&Image> = squares.iter().collect();
    for power_of_two in [false, true] {
        let options = AtlasOptions {
            max_size: 64,
            padding: 0,
            extrude: 0,
            power_of_two,
        };
        let atlas = build_atlas(&refs, &options).unwrap();
        for (square, rect) in squares.iter().zip(&atlas.rects) {
            assert_eq!(
                renew_image::ops::crop(&atlas.image, rect.x, rect.y, 5, 5).unwrap(),
                *square,
                "power_of_two {power_of_two}"
            );
        }
        if power_of_two {
            assert!(
                atlas.image.width().is_power_of_two() && atlas.image.height().is_power_of_two()
            );
        }
    }
    // Growth that stops at the cap is a refusal.
    let capped = AtlasOptions {
        max_size: 9,
        padding: 0,
        extrude: 0,
        power_of_two: false,
    };
    assert_eq!(build_atlas(&refs, &capped).unwrap_err(), Error::AtlasFull);
    // An image of another format is converted to the first one's.
    let rgba = Image::from_raw(2, 2, PixelFormat::Rgba8, false, vec![255; 16]).unwrap();
    let mixed = build_atlas(&[&squares[0], &rgba], &AtlasOptions::default()).unwrap();
    assert_eq!(mixed.image.format(), PixelFormat::R8);
}
