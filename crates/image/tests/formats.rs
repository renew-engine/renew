//! Decoding by content: the layouts and side channels of PNG and JPEG that
//! the other suites do not reach.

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

use renew_image::{
    DecodeOptions, Decoded, Error, FileFormat, Image, Limits, PixelFormat, decode_with,
};
use renew_png::read::Layout;
use renew_png::write::{WriteOptions, write};

const TWELVE_BIT_GREY: [u8; 174] = [
    255, 216, 255, 219, 0, 67, 0, 16, 11, 12, 14, 12, 10, 16, 14, 13, 14, 18, 17, 16, 19, 24, 40,
    26, 24, 22, 22, 24, 49, 35, 37, 29, 40, 58, 51, 61, 60, 57, 51, 56, 55, 64, 72, 92, 78, 64, 68,
    87, 69, 55, 56, 80, 109, 81, 87, 95, 98, 103, 104, 103, 62, 77, 113, 121, 112, 100, 120, 92,
    101, 103, 99, 255, 193, 0, 11, 12, 0, 16, 0, 16, 1, 1, 17, 0, 255, 196, 0, 20, 0, 1, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 255, 196, 0, 26, 16, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 4, 9, 33, 53, 83, 193, 255, 218, 0, 8, 1, 1, 0, 0, 63, 0, 56, 200, 194, 66,
    5, 171, 192, 250, 17, 132, 132, 11, 87, 128, 31, 163, 9, 8, 22, 175, 3, 232, 70, 18, 16, 45,
    94, 15, 255, 217,
];
const TWELVE_BIT_COLOUR: [u8; 301] = [
    255, 216, 255, 219, 0, 67, 0, 16, 11, 12, 14, 12, 10, 16, 14, 13, 14, 18, 17, 16, 19, 24, 40,
    26, 24, 22, 22, 24, 49, 35, 37, 29, 40, 58, 51, 61, 60, 57, 51, 56, 55, 64, 72, 92, 78, 64, 68,
    87, 69, 55, 56, 80, 109, 81, 87, 95, 98, 103, 104, 103, 62, 77, 113, 121, 112, 100, 120, 92,
    101, 103, 99, 255, 219, 0, 67, 1, 32, 22, 24, 28, 24, 20, 32, 28, 26, 28, 36, 34, 32, 38, 48,
    80, 52, 48, 44, 44, 48, 98, 70, 74, 58, 80, 116, 102, 122, 120, 114, 102, 112, 110, 128, 144,
    184, 156, 128, 136, 174, 138, 110, 112, 160, 218, 162, 174, 190, 196, 206, 208, 206, 124, 154,
    226, 242, 224, 200, 240, 184, 202, 206, 198, 255, 193, 0, 17, 12, 0, 8, 0, 8, 3, 1, 17, 0, 2,
    17, 1, 3, 17, 1, 255, 196, 0, 20, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 255,
    196, 0, 21, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 5, 255, 196, 0, 27, 16, 0, 0,
    7, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 9, 38, 53, 67, 82, 225, 255, 196, 0, 28, 17, 0,
    0, 6, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 8, 36, 66, 51, 52, 81, 82, 255, 218, 0, 12,
    3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 60, 16, 116, 65, 141, 107, 230, 142, 11, 230, 49, 253, 107,
    189, 200, 18, 48, 83, 248, 15, 185, 144, 255, 217,
];

fn full(bytes: &[u8]) -> Decoded {
    decode_with(bytes, &DecodeOptions::default()).unwrap()
}

const BASELINE: &[u8] = include_bytes!("../../jpeg/tests/fixtures/baseline_420.jpg");

fn png(width: u32, height: u32, layout: Layout, data: &[u8]) -> Vec<u8> {
    write(width, height, layout, data, &WriteOptions::default()).unwrap()
}

/// `jpeg` with `segment` (a whole marker segment) placed after its start of image.
fn with_segment(jpeg: &[u8], marker: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, marker];
    out.extend_from_slice(&u16::try_from(body.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn exif_orientation(orientation: u16) -> Vec<u8> {
    let mut body = b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
    body.extend_from_slice(&orientation.to_be_bytes());
    body.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    body
}

#[test]
fn sixteen_bit_pngs_widen_to_four_channels() {
    // Rgb16 gains an opaque alpha.
    let rgb: Vec<u8> = (0..12).collect();
    let decoded = full(&png(2, 1, Layout::Rgb16, &rgb));
    assert_eq!(decoded.image.format(), PixelFormat::Rgba16);
    assert_eq!(
        decoded.image.data(),
        &[0, 1, 2, 3, 4, 5, 255, 255, 6, 7, 8, 9, 10, 11, 255, 255]
    );
    // Grey with alpha repeats the grey over the three colour channels.
    let grey_alpha = [10u8, 11, 20, 21, 30, 31, 40, 41];
    let decoded = full(&png(2, 1, Layout::GreyAlpha16, &grey_alpha));
    assert_eq!(decoded.image.format(), PixelFormat::Rgba16);
    assert_eq!(
        decoded.image.data(),
        &[
            10, 11, 10, 11, 10, 11, 20, 21, 30, 31, 30, 31, 30, 31, 40, 41
        ]
    );
    // The limits are checked against the widened size, not the stored one.
    let tight = DecodeOptions {
        limits: Limits {
            max_bytes: 11,
            ..Limits::default()
        },
        ..DecodeOptions::default()
    };
    assert!(matches!(
        decode_with(&png(2, 1, Layout::Rgb16, &rgb), &tight),
        Err(Error::TooLarge { .. })
    ));
}

#[test]
fn jpeg_samples_come_back_as_the_formats_images_use() {
    let decoded = full(BASELINE);
    assert_eq!(decoded.format, FileFormat::Jpeg);
    assert_eq!(decoded.image.format(), PixelFormat::Rgba8);
    assert!(decoded.image.is_srgb());
    assert!(decoded.image.data().chunks(4).all(|p| p[3] == 255));
    assert!(!decoded.truncated && !decoded.damaged);

    let grey = full(&TWELVE_BIT_GREY);
    assert_eq!(grey.image.format(), PixelFormat::R16);
    assert_eq!((grey.image.width(), grey.image.height()), (16, 16));
    let colour = full(&TWELVE_BIT_COLOUR);
    assert_eq!(colour.image.format(), PixelFormat::Rgba16);
    assert!(colour.image.data().chunks(8).all(|p| p[6..8] == [255, 255]));

    let tight = DecodeOptions {
        limits: Limits {
            max_bytes: 8 * 8 * 6 + 600,
            ..Limits::default()
        },
        ..DecodeOptions::default()
    };
    assert!(decode_with(&TWELVE_BIT_COLOUR, &tight).is_err());
}

#[test]
fn jpeg_density_is_reported_in_pixels_per_metre() {
    let jfif = |units: u8, x: u16, y: u16| {
        let mut body = b"JFIF\0\x01\x01".to_vec();
        body.push(units);
        body.extend_from_slice(&x.to_be_bytes());
        body.extend_from_slice(&y.to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        let mut file = BASELINE.to_vec();
        assert_eq!(
            file[2..4],
            [0xFF, 0xE0],
            "the fixture opens with its own JFIF segment"
        );
        let length = usize::from(u16::from_be_bytes([file[4], file[5]]));
        file.splice(6..4 + length, body);
        file
    };
    let inch = full(&jfif(1, 254, 127)).density.unwrap();
    assert!((inch.0 - 10_000.0).abs() < 1.0 && (inch.1 - 5_000.0).abs() < 1.0);
    let centimetre = full(&jfif(2, 30, 60)).density.unwrap();
    assert_eq!(centimetre, (3000.0, 6000.0));
    assert_eq!(full(&jfif(0, 1, 1)).density, None);
}

#[test]
fn orientation_is_reported_and_applied_on_request() {
    let flagged = with_segment(BASELINE, 0xE1, &exif_orientation(6));
    let plain = full(&flagged);
    assert_eq!(plain.orientation, Some(6));
    let (w, h) = (plain.image.width(), plain.image.height());
    assert_ne!(w, h);
    let upright = decode_with(
        &flagged,
        &DecodeOptions {
            apply_orientation: true,
            ..DecodeOptions::default()
        },
    )
    .unwrap();
    assert_eq!((upright.image.width(), upright.image.height()), (h, w));
    assert_eq!(upright.orientation, Some(6));
    let _: &Image = &upright.image;
}

#[test]
fn a_cut_jpeg_decodes_and_says_so() {
    let decoded = full(&BASELINE[..BASELINE.len() - 60]);
    assert!(decoded.truncated);
    let mut bad = BASELINE.to_vec();
    let at = bad.len() - 40;
    for byte in &mut bad[at..at + 30] {
        *byte = 0x5A;
    }
    let flagged = full(&bad);
    assert!(flagged.damaged || flagged.truncated);
}
