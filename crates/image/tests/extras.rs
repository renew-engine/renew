//! Smaller gaps: WebP alpha planes and canvases, TGA width, atlases that
//! grow by powers of two, the block compressor on awkward blocks, and
//! sixteen-bit colour conversion.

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

use renew_image::atlas::{AtlasOptions, build_atlas};
use renew_image::bc::{decode_blocks, encode_bc1, encode_bc3, encode_bc4};
use renew_image::ops;
use renew_image::texture::{TextureFormat, decode_texture};
use renew_image::{Error, Image, PixelFormat, decode, encode_tga};

const LOSSY: [u8; 208] = [
    82, 73, 70, 70, 200, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 32, 188, 0, 0, 0, 48, 6, 0, 157, 1,
    42, 24, 0, 20, 0, 62, 181, 74, 158, 74, 39, 36, 34, 161, 176, 8, 0, 224, 22, 137, 108, 0, 157,
    50, 132, 112, 55, 174, 241, 64, 101, 23, 225, 220, 73, 11, 49, 64, 49, 132, 3, 126, 20, 252,
    153, 19, 175, 235, 33, 108, 7, 130, 64, 0, 254, 226, 40, 213, 202, 103, 244, 86, 59, 220, 148,
    218, 23, 172, 24, 49, 208, 255, 240, 208, 190, 255, 106, 80, 3, 79, 162, 175, 207, 47, 42, 212,
    51, 53, 203, 236, 123, 55, 220, 144, 172, 117, 237, 207, 129, 229, 164, 138, 237, 28, 142, 130,
    39, 251, 142, 226, 131, 242, 43, 144, 238, 182, 126, 145, 252, 27, 161, 220, 223, 25, 183, 249,
    31, 50, 184, 64, 199, 188, 42, 89, 13, 209, 119, 140, 227, 74, 100, 135, 201, 173, 210, 59,
    118, 71, 248, 190, 24, 99, 26, 126, 99, 205, 156, 59, 81, 68, 79, 237, 235, 191, 77, 228, 142,
    126, 56, 125, 189, 235, 255, 6, 190, 107, 163, 11, 130, 157, 0, 0, 0,
];

fn riff(chunks: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(4 + chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(chunks);
    out
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
    out
}

#[test]
fn raw_alpha_planes_are_unfiltered_by_the_method_in_their_header() {
    let (w, h) = (24usize, 20usize);
    let alpha: Vec<u8> = (0..w * h)
        .map(|i| ((i * 7 + i / w * 3) % 256) as u8)
        .collect();
    let lossy = &LOSSY[12..];
    for filter in 0u8..4 {
        // The forward filter: each byte minus its prediction.
        let mut coded = alpha.clone();
        for index in 0..alpha.len() {
            let (x, y) = (index % w, index / w);
            let left = if x > 0 {
                i32::from(alpha[index - 1])
            } else {
                0
            };
            let above = if y > 0 {
                i32::from(alpha[index - w])
            } else {
                0
            };
            let corner = if x > 0 && y > 0 {
                i32::from(alpha[index - w - 1])
            } else {
                0
            };
            let predicted = match (x, y, filter) {
                (0, 0, _) | (_, _, 0) => 0,
                (0, _, _) | (1.., 1.., 2) => above,
                (_, 0, _) | (_, _, 1) => left,
                _ => (left + above - corner).clamp(0, 255),
            };
            coded[index] = alpha[index].wrapping_sub(predicted as u8);
        }
        let mut body = vec![filter << 2];
        body.extend_from_slice(&coded);
        let mut chunks = chunk(b"ALPH", &body);
        chunks.extend_from_slice(lossy);
        let image = decode(&riff(&chunks)).unwrap();
        let got: Vec<u8> = image.data().chunks(4).map(|p| p[3]).collect();
        assert_eq!(got, alpha, "filter {filter}");
    }
    // A missing plane, an empty chunk and an unknown method.
    let mut short = chunk(b"ALPH", &[0, 1, 2, 3]);
    short.extend_from_slice(lossy);
    assert!(matches!(
        decode(&riff(&short)),
        Err(Error::Truncated { .. })
    ));
    let mut empty = chunk(b"ALPH", &[]);
    empty.extend_from_slice(lossy);
    assert!(matches!(
        decode(&riff(&empty)),
        Err(Error::Malformed { .. })
    ));
    let mut method = chunk(b"ALPH", &[2]);
    method.extend_from_slice(lossy);
    assert!(matches!(
        decode(&riff(&method)),
        Err(Error::Malformed { .. })
    ));
}

#[test]
fn a_canvas_must_match_its_picture() {
    // VP8X says 5x5; the lossy picture is 24x20.
    let mut canvas = vec![0u8; 10];
    canvas[4] = 4;
    canvas[7] = 4;
    let mut chunks = chunk(b"VP8X", &canvas);
    chunks.extend_from_slice(&LOSSY[12..]);
    assert!(matches!(
        decode(&riff(&chunks)),
        Err(Error::Malformed { .. })
    ));
    // And the right canvas decodes.
    canvas[4] = 23;
    canvas[7] = 19;
    let mut chunks = chunk(b"VP8X", &canvas);
    chunks.extend_from_slice(&LOSSY[12..]);
    assert_eq!(decode(&riff(&chunks)).unwrap().width(), 24);
}

#[test]
fn a_lossless_picture_must_match_its_canvas_too() {
    // A 1x1 lossless picture: header, no transform, one literal.
    let stream = [0x2F, 0, 0, 0, 0, 0x88, 0x88, 0x08];
    let alone = decode(&riff(&chunk(b"VP8L", &stream))).unwrap();
    assert_eq!(
        (alone.width(), alone.height(), alone.data()),
        (1, 1, &[0u8; 4][..])
    );
    let mut canvas = vec![0u8; 10];
    canvas[4] = 4;
    let mut chunks = chunk(b"VP8X", &canvas);
    chunks.extend_from_slice(&chunk(b"VP8L", &stream));
    assert!(matches!(
        decode(&riff(&chunks)),
        Err(Error::Malformed {
            what: "picture and canvas sizes differ",
            ..
        })
    ));
}

#[test]
fn a_tga_cannot_be_wider_than_sixteen_bits() {
    let wide = Image::new(70_000, 1, PixelFormat::R8).unwrap();
    assert!(matches!(
        encode_tga(&wide, false),
        Err(Error::TooLarge { .. })
    ));
    let tall = Image::new(1, 70_000, PixelFormat::R8).unwrap();
    assert!(matches!(
        encode_tga(&tall, true),
        Err(Error::TooLarge { .. })
    ));
}

#[test]
fn power_of_two_atlases_double_the_shorter_side() {
    let squares: Vec<Image> = (0..3)
        .map(|i| Image::from_raw(9, 9, PixelFormat::R8, false, vec![i + 1; 81]).unwrap())
        .collect();
    let refs: Vec<&Image> = squares.iter().collect();
    let atlas = build_atlas(
        &refs,
        &AtlasOptions {
            max_size: 128,
            padding: 0,
            extrude: 0,
            power_of_two: true,
        },
    )
    .unwrap();
    assert!(atlas.image.width().is_power_of_two() && atlas.image.height().is_power_of_two());
    for (square, rect) in squares.iter().zip(&atlas.rects) {
        assert_eq!(
            ops::crop(&atlas.image, rect.x, rect.y, 9, 9).unwrap(),
            *square
        );
    }
}

#[test]
fn sixteen_bit_and_float_sources_are_decoded_to_linear() {
    let grey = Image::from_raw(
        1,
        1,
        PixelFormat::R16,
        true,
        0x8000u16.to_le_bytes().to_vec(),
    )
    .unwrap();
    let linear = ops::convert(&grey, PixelFormat::R16, false);
    let value = u16::from_le_bytes([linear.data()[0], linear.data()[1]]);
    // sRGB 0.5 is about 0.214 in linear light.
    assert!((13_800..14_300).contains(&value), "{value}");
    let again = ops::convert(&linear, PixelFormat::R16, true);
    let back = u16::from_le_bytes([again.data()[0], again.data()[1]]);
    assert!(back.abs_diff(0x8000) < 64);
}

#[test]
fn masked_dds_pixels_with_a_missing_colour_mask_read_zero_there() {
    let mut header = [0u32; 31];
    header[0] = 124;
    header[1] = 0x1007;
    header[2] = 1;
    header[3] = 1;
    header[6] = 1;
    header[18] = 32;
    header[19] = 0x40;
    header[21] = 32;
    header[22] = 0x00FF_0000;
    header[24] = 0x0000_00FF;
    let mut bytes = b"DDS ".to_vec();
    for word in header {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&[9, 8, 7, 6]);
    let image = decode_texture(&bytes).unwrap().to_image().unwrap();
    assert_eq!(image.data(), &[7, 0, 9, 255]);
}

fn dds_header(pf_flags: u32, bits: u32, masks: [u32; 4], width: u32) -> Vec<u8> {
    let mut header = [0u32; 31];
    header[0] = 124;
    header[1] = 0x1007;
    header[2] = 1;
    header[3] = width;
    header[6] = 1;
    header[18] = 32;
    header[19] = pf_flags;
    header[21] = bits;
    header[22..26].copy_from_slice(&masks);
    let mut bytes = b"DDS ".to_vec();
    for word in header {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes
}

#[test]
fn sixteen_bit_luminance_without_alpha_and_special_half_values() {
    let mut bytes = dds_header(0x2_0000, 16, [0xFFFF, 0, 0, 0], 1);
    bytes.extend_from_slice(&[0xCD, 0xAB]);
    let image = decode_texture(&bytes).unwrap().to_image().unwrap();
    assert_eq!(image.format(), PixelFormat::R8);
    assert_eq!(image.data(), &[0xAB]);
    // Half floats: infinity, NaN, a subnormal and a negative.
    let mut half = dds_header(0x4, 0, [0; 4], 4);
    half[84..88].copy_from_slice(&111u32.to_le_bytes());
    for value in [0x7C00u16, 0x7E00, 0x0001, 0xBC00] {
        half.extend_from_slice(&value.to_le_bytes());
    }
    let image = decode_texture(&half).unwrap().to_image().unwrap();
    assert!(image.pixel(0, 0)[0].is_infinite());
    assert!(image.pixel(1, 0)[0].is_nan());
    assert!(image.pixel(2, 0)[0] > 0.0 && image.pixel(2, 0)[0] < 1e-6);
    assert_eq!(image.pixel(3, 0)[0], -1.0);
}

fn block_pixels(mut pattern: impl FnMut(usize) -> [u8; 4]) -> Image {
    let data: Vec<u8> = (0..16).flat_map(&mut pattern).collect();
    Image::from_raw(4, 4, PixelFormat::Rgba8, false, data).unwrap()
}

#[test]
fn the_colour_compressor_survives_blocks_of_every_awkward_shape() {
    let mut seed = 12345u32;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut cases: Vec<Image> = Vec::new();
    // Flat, and flat with one texel a level away.
    cases.push(block_pixels(|_| [100, 100, 100, 255]));
    cases.push(block_pixels(|i| [100 + u8::from(i == 3), 100, 100, 255]));
    cases.push(block_pixels(|i| [0, 0, 0, if i == 5 { 0 } else { 255 }]));
    cases.push(block_pixels(|_| [0, 0, 0, 0]));
    cases.push(block_pixels(|i| [(i * 16) as u8, 0, 0, 255]));
    cases.push(block_pixels(|i| [255, 255 - (i * 16) as u8, 255, 255]));
    for _ in 0..400 {
        let base = random();
        let spread = 1 + random() % 40;
        cases.push(block_pixels(|_| {
            let r = random();
            [
                ((base & 255) + r % spread) as u8,
                (((base >> 8) & 255) + (r >> 8) % spread) as u8,
                (((base >> 16) & 255) + (r >> 16) % spread) as u8,
                if r >> 30 == 0 { 0 } else { 255 },
            ]
        }));
    }
    for source in &cases {
        let bc1 = decode_blocks(TextureFormat::Bc1, 4, 4, &encode_bc1(source).unwrap()).unwrap();
        let bc3 = decode_blocks(TextureFormat::Bc3, 4, 4, &encode_bc3(source).unwrap()).unwrap();
        // Alpha survives BC3 within its eight-level interpolation.
        for (a, b) in bc3.data().chunks(4).zip(source.data().chunks(4)) {
            assert!(a[3].abs_diff(b[3]) <= 20);
        }
        // Where BC1 keeps a texel opaque its colour is close to the source.
        let mut worst = 0u32;
        for (a, b) in bc1.data().chunks(4).zip(source.data().chunks(4)) {
            if b[3] >= 128 && a[3] == 255 {
                worst = worst.max(u32::from(a[0].abs_diff(b[0])));
            }
        }
        let spread = source
            .data()
            .chunks(4)
            .filter(|p| p[3] >= 128)
            .map(|p| p[0])
            .fold((255u8, 0u8), |(lo, hi), v| (lo.min(v), hi.max(v)));
        assert!(worst <= u32::from(spread.1.saturating_sub(spread.0)).max(8) + 8);
    }
    for level in 0..=255u8 {
        for tint in [0u8, 3, 9] {
            let flat = block_pixels(|_| {
                [
                    level,
                    level.saturating_add(tint),
                    level.saturating_sub(tint),
                    255,
                ]
            });
            let back =
                decode_blocks(TextureFormat::Bc1, 4, 4, &encode_bc1(&flat).unwrap()).unwrap();
            for (a, b) in back.data().chunks(4).zip(flat.data().chunks(4)) {
                assert!(
                    a[0].abs_diff(b[0]) <= 6 && a[1].abs_diff(b[1]) <= 4,
                    "{a:?} vs {b:?}"
                );
            }
        }
    }
    let grey = Image::from_raw(4, 4, PixelFormat::R8, false, vec![200; 16]).unwrap();
    let flat = decode_blocks(TextureFormat::Bc4, 4, 4, &encode_bc4(&grey, 0).unwrap()).unwrap();
    assert!(flat.data().iter().all(|v| v.abs_diff(200) <= 2));
}

#[test]
fn nearly_flat_blocks_stay_within_a_level_or_two() {
    let mut seed = 0x9E37_79B9u32;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..6000 {
        let base = [
            (random() % 256) as u8,
            (random() % 256) as u8,
            (random() % 256) as u8,
        ];
        let flips = random() % 4;
        let block = block_pixels(|i| {
            let bump = u8::from(i as u32 % 16 < flips);
            [
                base[0].saturating_add(bump),
                base[1].saturating_add(bump * (random() % 2) as u8),
                base[2].saturating_sub(bump),
                255,
            ]
        });
        let back = decode_blocks(TextureFormat::Bc1, 4, 4, &encode_bc1(&block).unwrap()).unwrap();
        for (a, b) in back.data().chunks(4).zip(block.data().chunks(4)) {
            assert!(
                a[0].abs_diff(b[0]) <= 9 && a[1].abs_diff(b[1]) <= 6 && a[2].abs_diff(b[2]) <= 9,
                "{a:?} vs {b:?}"
            );
        }
    }
}
