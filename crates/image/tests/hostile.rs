//! Files built to cost far more than they weigh: each must be refused, or
//! decoded within the caller's limits, before the decoder pays for what the
//! header claims.

// Helpers outside a `#[test]` function are not covered by the test
// allowances, and a failed `unwrap` here is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::chunks_exact_to_as_chunks,
    clippy::too_many_lines,
    clippy::trivially_copy_pass_by_ref
)]

use renew_image::texture::TextureFormat;
use renew_image::{
    DecodeOptions, Error, Image, Limits, PixelFormat, bc, decode, decode_with, encode_exr,
    encode_png,
};

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(id);
    out.extend_from_slice(body);
    let mut hashed = id.to_vec();
    hashed.extend_from_slice(body);
    out.extend_from_slice(&crc32(&hashed).to_be_bytes());
    out
}

fn with_limits(limits: Limits) -> DecodeOptions {
    DecodeOptions {
        limits,
        apply_orientation: false,
    }
}

#[test]
fn png_limits_bind_on_the_real_header_before_anything_is_inflated() {
    // An 8192x8192 grey header whose data is not even a zlib stream: if the
    // limits were applied after inflating, the answer would be a zlib error.
    let mut header = Vec::new();
    header.extend_from_slice(&8192u32.to_be_bytes());
    header.extend_from_slice(&8192u32.to_be_bytes());
    header.extend_from_slice(&[8, 0, 0, 0, 0]);
    let signature = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut honest = signature.to_vec();
    honest.extend(chunk(b"IHDR", &header));
    honest.extend(chunk(b"IDAT", &[0, 0, 0, 0]));
    honest.extend(chunk(b"IEND", &[]));
    let tiny = Limits {
        max_width: 64,
        max_height: 64,
        max_bytes: 4096,
        ..Limits::default()
    };
    assert!(matches!(
        decode_with(&honest, &with_limits(tiny)),
        Err(Error::TooLarge {
            width: 8192,
            height: 8192
        })
    ));
    // The same header behind a decoy chunk that says 1x1: refused as a
    // malformed file, never sized from the decoy.
    let mut decoy = signature.to_vec();
    let mut small = Vec::new();
    small.extend_from_slice(&1u32.to_be_bytes());
    small.extend_from_slice(&1u32.to_be_bytes());
    small.extend_from_slice(&[8, 0, 0, 0, 0]);
    decoy.extend(chunk(b"deCy", &small));
    decoy.extend_from_slice(&honest[8..]);
    assert!(matches!(
        decode_with(&decoy, &with_limits(tiny)),
        Err(Error::Png(_))
    ));
    // The byte limit counts the format the picture is returned in: an
    // RGB file becomes RGBA, a 16-bit one stays 16-bit.
    let mut image = Image::new(100, 100, PixelFormat::Rgba16).unwrap();
    for (at, byte) in image.data_mut().iter_mut().enumerate() {
        *byte = (at % 251) as u8;
    }
    let png = encode_png(&image).unwrap();
    let just_under = Limits {
        max_bytes: 100 * 100 * 8 - 1,
        ..Limits::default()
    };
    assert!(matches!(
        decode_with(&png, &with_limits(just_under)),
        Err(Error::TooLarge { .. })
    ));
    let exact = Limits {
        max_bytes: 100 * 100 * 8,
        ..Limits::default()
    };
    assert!(decode_with(&png, &with_limits(exact)).is_ok());

    // A pHYs chunk in metres becomes the density; an aspect ratio does not.
    let with_phys = |unit: u8| {
        let mut body = 2835u32.to_be_bytes().to_vec();
        body.extend_from_slice(&5670u32.to_be_bytes());
        body.push(unit);
        let mut file = png[..33].to_vec();
        file.extend(chunk(b"pHYs", &body));
        file.extend_from_slice(&png[33..]);
        file
    };
    let options = DecodeOptions::default();
    let metres = decode_with(&with_phys(1), &options).unwrap();
    assert_eq!(metres.density, Some((2835.0, 5670.0)));
    assert_eq!(decode_with(&with_phys(0), &options).unwrap().density, None);
}

/// A BMP with a 40-byte header, a one-entry palette and `pixels`.
fn rle_bmp(width: i32, height: i32, pixels: &[u8]) -> Vec<u8> {
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&[0; 8]);
    bmp.extend_from_slice(&(14u32 + 40 + 4).to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&width.to_le_bytes());
    bmp.extend_from_slice(&height.to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&8u16.to_le_bytes());
    bmp.extend_from_slice(&1u32.to_le_bytes());
    bmp.extend_from_slice(&[0; 12]);
    bmp.extend_from_slice(&1u32.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&[10, 20, 30, 0]);
    bmp.extend_from_slice(pixels);
    bmp
}

#[test]
fn run_length_bmp_needs_an_end_and_names_its_pixels_bottom_up() {
    // Two pixels on the bottom row, then end of bitmap: the rest is the
    // background, and rows come out top first.
    let whole = decode(&rle_bmp(2, 2, &[2, 0, 0, 1])).unwrap();
    assert_eq!(whole.data(), [30, 20, 10, 255].repeat(4));
    // A stream that stops without an end code or a last row is truncated.
    assert!(matches!(
        decode(&rle_bmp(4, 4, &[2, 0])),
        Err(Error::Truncated { .. })
    ));
    assert!(matches!(
        decode(&rle_bmp(4, 4, &[])),
        Err(Error::Truncated { .. })
    ));
    // An index past the palette is still refused by name.
    assert!(matches!(
        decode(&rle_bmp(4, 4, &[1, 5, 0, 1])),
        Err(Error::Malformed { .. })
    ));
    // Run-length rows are bottom-up by definition: a negative (top-down)
    // height is refused by name, not decoded upside down.
    assert!(matches!(
        decode(&rle_bmp(2, -2, &[2, 0, 0, 1])),
        Err(Error::Malformed {
            what: "top-down run-length bitmap",
            ..
        })
    ));
}

#[test]
fn hdr_and_exr_pay_only_for_data_the_file_holds() {
    // 16 KiB of zeros behind a 16384x4096 header: every flat pixel costs
    // four bytes, so the file is truncated a quarter of the way into its
    // first line, and nothing picture-sized is allocated on the way.
    let mut hdr = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 4096 +X 16384\n".to_vec();
    hdr.extend(std::iter::repeat_n(0u8, 4096 * 4));
    assert!(matches!(decode(&hdr), Err(Error::Truncated { .. })));

    // An EXR whose offset table names its first chunk three times.
    let floats: Vec<f32> = (0..8 * 40 * 4).map(|at| (at % 13) as f32).collect();
    let image = Image::from_f32(8, 40, &floats).unwrap();
    let mut exr = encode_exr(&image).unwrap();
    assert_eq!(decode(&exr).unwrap().data(), image.data());
    let read = |bytes: &[u8], at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let chunks = 40usize.div_ceil(16);
    let table = (0..exr.len() - 8)
        .find(|&at| read(&exr, at) == (at + 8 * chunks) as u64)
        .expect("the offset table");
    let first = exr[table..table + 8].to_vec();
    for entry in 1..chunks {
        exr[table + entry * 8..table + entry * 8 + 8].copy_from_slice(&first);
    }
    assert!(matches!(decode(&exr), Err(Error::Malformed { .. })));
}

/// A single-part scanline EXR header for `width` x `height`, one half
/// channel `Y`, the given compression, and nothing after the header.
fn exr_header(width: i32, height: i32, compression: u8) -> Vec<u8> {
    let mut v = vec![0x76, 0x2F, 0x31, 0x01];
    v.extend_from_slice(&2u32.to_le_bytes());
    let mut attribute = |name: &str, kind: &str, value: &[u8]| {
        v.extend_from_slice(name.as_bytes());
        v.push(0);
        v.extend_from_slice(kind.as_bytes());
        v.push(0);
        v.extend_from_slice(&(value.len() as u32).to_le_bytes());
        v.extend_from_slice(value);
    };
    let mut channels = b"Y\0".to_vec();
    channels.extend_from_slice(&1u32.to_le_bytes());
    channels.extend_from_slice(&[0; 4]);
    channels.extend_from_slice(&1u32.to_le_bytes());
    channels.extend_from_slice(&1u32.to_le_bytes());
    channels.push(0);
    attribute("channels", "chlist", &channels);
    attribute("compression", "compression", &[compression]);
    let mut window = Vec::new();
    for value in [0i32, 0, width - 1, height - 1] {
        window.extend_from_slice(&value.to_le_bytes());
    }
    attribute("dataWindow", "box2i", &window);
    v.push(0);
    v
}

#[test]
fn compressed_exr_must_hold_the_shortest_data_its_chunks_could_be() {
    // A header and an offset table of zeros, and nothing else: the
    // smallest run-length or deflate data for 2048 x 2048 half samples
    // is longer than the file, so it is refused before the picture is
    // allocated (it used to be allocated and filled, then the first chunk
    // failed).
    for (compression, lines) in [(1u8, 1usize), (2, 1), (3, 16)] {
        let mut exr = exr_header(2048, 2048, compression);
        exr.resize(exr.len() + 2048usize.div_ceil(lines) * 16, 0);
        assert!(
            matches!(decode(&exr), Err(Error::Truncated { .. })),
            "compression {compression}: {:?}",
            decode(&exr)
        );
    }
    // A real ZIP file of the same kind decodes, near the shortest it can be.
    let flat = Image::from_f32(64, 64, &vec![0.5f32; 64 * 64 * 4]).unwrap();
    let exr = encode_exr(&flat).unwrap();
    assert_eq!(decode(&exr).unwrap().data(), flat.data());
}

/// A flat (uncompressed) Radiance file whose pixel at line `l`, position
/// `p` along it is `(l + 1, p + 1, 0)`.
fn hdr_lines(resolution: &str, lines: usize, length: usize) -> Vec<u8> {
    let mut hdr = format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n{resolution}\n").into_bytes();
    for line in 0..lines {
        for along in 0..length {
            hdr.extend_from_slice(&[line as u8 + 1, along as u8 + 1, 0, 136]);
        }
    }
    hdr
}

#[test]
fn hdr_keeps_exactly_its_picture_in_every_orientation() {
    // Rows top-down, columns left to right, and columns mirrored both
    // ways: each line lands where the axes say, and the image keeps a
    // buffer exactly its size (a growing one used to keep up to twice).
    let rows = decode(&hdr_lines("-Y 5 +X 3", 5, 3)).unwrap();
    let columns = decode(&hdr_lines("+X 3 -Y 5", 3, 5)).unwrap();
    let mirrored = decode(&hdr_lines("-X 3 +Y 5", 3, 5)).unwrap();
    for (y, x) in (0..5u32).flat_map(|y| (0..3u32).map(move |x| (y, x))) {
        let (x1, y1) = (x as f32 + 1.0, y as f32 + 1.0);
        assert_eq!(rows.pixel(x, y), [y1, x1, 0.0, 1.0]);
        assert_eq!(columns.pixel(x, y), [x1, y1, 0.0, 1.0]);
        assert_eq!(mirrored.pixel(x, y), [4.0 - x1, 6.0 - y1, 0.0, 1.0]);
    }
    for image in [rows, columns, mirrored] {
        let len = image.data().len();
        assert_eq!(image.into_raw().capacity(), len);
    }
}

#[test]
fn sizes_that_fit_a_usize_but_not_memory_are_refused_by_name() {
    use renew_image::ops::{self, Filter};
    // A terabyte and more: the size arithmetic is fine, the allocation is
    // not, and the answer is `TooLarge` rather than an aborted process.
    let side = 1u32 << 20;
    assert!(matches!(
        Image::new(side, side, PixelFormat::R8),
        Err(Error::TooLarge { .. })
    ));
    let small = Image::new(4, 2, PixelFormat::Rgba8).unwrap();
    assert!(matches!(
        ops::resize(&small, side, side, Filter::Box),
        Err(Error::TooLarge { .. })
    ));
    assert!(matches!(
        ops::equirect_to_cube(&small, 200_000),
        Err(Error::TooLarge { .. })
    ));
}

#[test]
fn the_jpeg_work_budget_is_set_through_the_image_limits() {
    // A progressive 64 x 64 grey frame of 2000 one-coefficient refinement
    // scans, each a single end-of-band run over every block.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
    jpeg.extend_from_slice(&[1u8; 64]);
    jpeg.extend_from_slice(&[0xFF, 0xC2, 0, 11, 8, 0, 64, 0, 64, 1, 1, 0x11, 0]);
    jpeg.extend_from_slice(&[0xFF, 0xC4, 0, 20, 0x10, 1]);
    jpeg.extend_from_slice(&[0u8; 15]);
    jpeg.push(0xE0);
    for _ in 0..2000 {
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0x00, 1, 1, 0x10]);
        jpeg.extend_from_slice(&[0x7F, 0xFF, 0x00, 0xFF, 0x00]);
    }
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    let decoded = decode_with(&jpeg, &DecodeOptions::default()).unwrap();
    assert!(
        decoded.damaged,
        "scans past the default budget are reported"
    );
    let none = Limits {
        max_passes: 0,
        ..Limits::default()
    };
    assert!(matches!(
        decode_with(&jpeg, &with_limits(none)),
        Err(Error::Jpeg(renew_jpeg::Error::NoImageData))
    ));
}

/// Every operation answers for NaN, infinities, zero, reversed and huge
/// arguments: an error or a documented result, never a panic or a hang.
#[test]
fn operations_answer_for_hostile_numbers() {
    use renew_image::atlas::{AtlasOptions, build_atlas, pack_rects};
    use renew_image::ops::{self, Edge, Filter, MipKind, MipOptions, ResizeOptions};
    use renew_image::texture::{Surface, Texture};

    let bad = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -1.0,
        0.0,
        1.0e30,
    ];
    let floats: Vec<f32> = (0..5 * 3 * 4).map(|at| bad[at % bad.len()]).collect();
    let wild = Image::from_f32(5, 3, &floats).unwrap();
    let sprite = Image::from_raw(5, 3, PixelFormat::Rgba8, true, (0..60).collect()).unwrap();
    for image in [&wild, &sprite] {
        let _ = image.to_rgba8();
        let _ = image.to_linear_f32();
        let _ = ops::premultiply(image);
        let _ = ops::unpremultiply(image);
        for filter in [
            Filter::Box,
            Filter::Bilinear,
            Filter::Bicubic,
            Filter::Lanczos3,
        ] {
            for (w, h) in [(1, 1), (2, 7), (11, 1)] {
                let options = ResizeOptions {
                    filter,
                    edge: Edge::Wrap,
                    ..ResizeOptions::default()
                };
                assert!(ops::resize_with(image, w, h, &options).is_ok());
            }
        }
        assert!(ops::resize(image, 0, 4, Filter::Box).is_err());
        assert!(ops::resize(image, u32::MAX, u32::MAX, Filter::Box).is_err());
        for cutoff in bad {
            let _ = ops::alpha_coverage(image, cutoff);
            for kind in [MipKind::Color, MipKind::Normal, MipKind::Data] {
                for max_levels in [Some(0), Some(u32::MAX), None] {
                    let options = MipOptions {
                        kind,
                        alpha_coverage: Some(cutoff),
                        max_levels,
                        ..MipOptions::default()
                    };
                    let chain = ops::mip_chain(image, &options).unwrap();
                    assert_eq!(chain[0].width(), image.width());
                }
            }
        }
        for strength in bad {
            let normals = ops::normal_from_height(image, strength, true);
            if !strength.is_finite() {
                // Documented: a strength that is not finite draws a flat map.
                assert!(
                    normals
                        .data()
                        .chunks_exact(4)
                        .all(|n| n == [128, 128, 255, 255])
                );
            }
        }
        assert!(ops::crop(image, u32::MAX, u32::MAX, u32::MAX, u32::MAX).is_err());
        assert!(ops::crop(image, 4, 0, 2, 1).is_err());
        assert!(image.view_rect(u32::MAX, 0, 2, 2).is_err());
        let mut target = image.clone();
        for (x, y) in [(i64::MIN, i64::MAX), (i64::MAX, 0), (-3, -1)] {
            ops::blit(&mut target, image, x, y);
        }
        for orientation in [0, 1, 8, 9, 255] {
            let _ = ops::orient(image, orientation);
        }
        assert!(ops::equirect_to_cube(image, 0).is_err());
        assert!(ops::equirect_to_cube(image, u32::MAX).is_err());
        let _ = ops::sh9_from_equirect(image);
    }
    for direction in [[f32::NAN; 3], [0.0; 3], [f32::INFINITY, 0.0, 0.0]] {
        let _ = ops::sh9_basis(direction);
        let _ = ops::sh9_irradiance(&[[f32::NAN; 3]; 9], direction);
    }

    // The packer and the atlas with sizes and options at the extremes.
    let _ = pack_rects(
        &[(0, 0), (u32::MAX, 1), (3, 3)],
        u32::MAX,
        u32::MAX,
        u32::MAX,
    );
    let _ = pack_rects(&[(3, 3)], 0, 0, 0);
    let options = AtlasOptions {
        max_size: u32::MAX,
        padding: u32::MAX,
        extrude: u32::MAX,
        power_of_two: false,
    };
    assert!(build_atlas(&[&sprite], &options).is_err());

    // A texture whose public fields contradict each other.
    let liar = Texture {
        format: TextureFormat::Bc1,
        srgb: true,
        width: 50_000,
        height: 50_000,
        layers: u32::MAX,
        cube: true,
        mip_levels: u32::MAX,
        surfaces: vec![Surface {
            width: 50_000,
            height: 50_000,
            data: Vec::new(),
        }],
    };
    assert!(liar.to_image().is_err());
    assert!(liar.level_image(u32::MAX, u32::MAX).is_err());
    let _ = renew_image::texture::encode_dds(&liar);
}

#[test]
fn block_decoding_checks_the_data_before_allocating() {
    // Ten gigabytes of picture for no blocks at all: refused by length,
    // before anything is allocated.
    assert!(matches!(
        bc::decode_blocks(TextureFormat::Bc1, 50_000, 50_000, &[]),
        Err(Error::DataLength { found: 0, .. })
    ));
}
