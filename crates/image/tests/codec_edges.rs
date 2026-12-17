//! File formats at their edges: every opcode a writer can emit, every
//! header a reader can meet, built here byte by byte.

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
    DecodeOptions, Error, FileFormat, Image, Limits, PixelFormat, decode, decode_with, encode_bmp,
    encode_hdr, encode_qoi, encode_tga, sniff,
};

fn rgba(width: u32, height: u32, pixels: &[[u8; 4]]) -> Image {
    Image::from_raw(width, height, PixelFormat::Rgba8, true, pixels.concat()).unwrap()
}

// ---- QOI ----------------------------------------------------------------

#[test]
fn qoi_round_trips_every_chunk_kind() {
    let mut pixels: Vec<[u8; 4]> = Vec::new();
    // A long run of the opening pixel, then of another, past the 62 limit.
    pixels.extend([[0, 0, 0, 255]; 70]);
    pixels.extend([[10, 20, 30, 255]; 130]);
    // Small differences, then luma-sized ones, then big jumps and alpha.
    pixels.extend([[11, 21, 31, 255], [10, 20, 30, 255], [9, 19, 29, 255]]);
    pixels.extend([[20, 38, 24, 255], [5, 5, 5, 255], [200, 100, 50, 255]]);
    pixels.extend([[200, 100, 50, 128], [1, 2, 3, 4], [200, 100, 50, 255]]);
    // The same pixel again later is an index into the recent set.
    pixels.extend([[1, 2, 3, 4], [10, 20, 30, 255]]);
    // And a run that ends the file.
    pixels.extend([[7, 7, 7, 255]; 5]);
    let image = rgba(pixels.len() as u32, 1, &pixels);
    let bytes = encode_qoi(&image).unwrap();
    assert_eq!(sniff(&bytes), Some(FileFormat::Qoi));
    assert_eq!(decode(&bytes).unwrap(), image);
    // Fully opaque images say three channels; linear data says so too.
    let mut opaque = rgba(2, 1, &[[1, 2, 3, 255], [4, 5, 6, 255]]);
    opaque.set_srgb(false);
    let bytes = encode_qoi(&opaque).unwrap();
    assert_eq!((bytes[12], bytes[13]), (3, 1));
    assert_eq!(decode(&bytes).unwrap(), opaque);
    assert!(matches!(
        encode_qoi(&Image::new(1, 1, PixelFormat::R8).unwrap()),
        Err(Error::PixelFormat { .. })
    ));
}

#[test]
fn qoi_headers_are_checked() {
    let good = encode_qoi(&rgba(1, 1, &[[1, 2, 3, 4]])).unwrap();
    let mut bad_channels = good.clone();
    bad_channels[12] = 2;
    assert!(matches!(
        decode(&bad_channels),
        Err(Error::Malformed { .. })
    ));
    let mut bad_space = good.clone();
    bad_space[13] = 2;
    assert!(matches!(decode(&bad_space), Err(Error::Malformed { .. })));
    assert!(matches!(decode(&good[..15]), Err(Error::Truncated { .. })));
}

// ---- HDR ----------------------------------------------------------------

const HDR_HEAD: &[u8] = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n";

fn hdr(resolution: &str, body: &[u8]) -> Vec<u8> {
    let mut out = HDR_HEAD.to_vec();
    out.extend_from_slice(resolution.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(body);
    out
}

#[test]
fn hdr_mantissas_that_round_up_carry_into_the_exponent() {
    let image = Image::from_f32(1, 1, &[1.999_999, 1.0, 0.5, 1.0]).unwrap();
    let back = decode(&encode_hdr(&image).unwrap()).unwrap().pixel(0, 0);
    assert!((back[0] - 2.0).abs() < 0.02, "{back:?}");
    assert!((back[1] - 1.0).abs() < 0.02 && (back[2] - 0.5).abs() < 0.02);
}

#[test]
fn hdr_flat_pixels_use_the_old_repeat_marker() {
    // Five pixels: one real pixel, then a marker repeating it four times.
    let body = [128, 64, 32, 129, 1, 1, 1, 4];
    let image = decode(&hdr("-Y 1 +X 5", &body)).unwrap();
    assert_eq!((image.width(), image.height()), (5, 1));
    let first = image.pixel(0, 0);
    for x in 1..5 {
        assert_eq!(image.pixel(x, 0), first);
    }
    // Two markers in a row: the second counts in units of 256.
    let body = [128, 64, 32, 129, 1, 1, 1, 2, 1, 1, 1, 0];
    let image = decode(&hdr("-Y 1 +X 3", &body)).unwrap();
    assert_eq!(image.pixel(2, 0), image.pixel(0, 0));
    // A marker with nothing before it is just a pixel.
    let body = [1, 1, 1, 129, 128, 64, 32, 129];
    let image = decode(&hdr("-Y 1 +X 2", &body)).unwrap();
    assert_ne!(image.pixel(0, 0), image.pixel(1, 0));
}

#[test]
fn hdr_headers_are_checked_and_axes_flip_the_picture() {
    let pixels = [
        128, 0, 0, 129, 0, 128, 0, 129, 0, 0, 128, 129, 128, 128, 0, 129,
    ];
    let upright = decode(&hdr("-Y 2 +X 2", &pixels)).unwrap();
    let flipped = decode(&hdr("+Y 2 +X 2", &pixels)).unwrap();
    assert_eq!(upright.pixel(0, 0), flipped.pixel(0, 1));
    let mirrored = decode(&hdr("-Y 2 -X 2", &pixels)).unwrap();
    assert_eq!(upright.pixel(0, 0), mirrored.pixel(1, 0));
    let columns = decode(&hdr("+X 2 -Y 2", &pixels)).unwrap();
    assert_eq!((columns.width(), columns.height()), (2, 2));
    for bad in ["-Y 2", "-Y two +X 2", "-Y 2 +Y 2", "-Z 2 +X 2"] {
        assert!(
            matches!(decode(&hdr(bad, &pixels)), Err(Error::Malformed { .. })),
            "{bad}"
        );
    }
    let mut wrong = b"#?RADIANCE\nFORMAT=32-bit_rle_xyze\n\n-Y 1 +X 1\n".to_vec();
    wrong.extend_from_slice(&[0; 4]);
    assert!(matches!(decode(&wrong), Err(Error::Unsupported { .. })));
    assert!(matches!(
        decode(b"#?RADIANCE"),
        Err(Error::Truncated { .. })
    ));
    // A very wide line names a long pixel run in a few bytes and is refused
    // for lack of data before anything is allocated.
    let wide = DecodeOptions {
        limits: Limits {
            max_width: 100_000,
            ..Limits::default()
        },
        ..DecodeOptions::default()
    };
    for width in [300, 70_000] {
        let file = hdr(&format!("-Y 1 +X {width}"), &[2, 2, 0, 0]);
        assert!(matches!(
            decode_with(&file, &wide),
            Err(Error::Truncated { .. })
        ));
    }
}

// ---- TGA ----------------------------------------------------------------

fn tga_header(kind: u8, width: u16, height: u16, bits: u8, descriptor: u8) -> Vec<u8> {
    let mut h = vec![0, 0, kind, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    h.extend_from_slice(&width.to_le_bytes());
    h.extend_from_slice(&height.to_le_bytes());
    h.push(bits);
    h.push(descriptor);
    h
}

const TGA_FOOTER: &[u8; 26] = b"\0\0\0\0\0\0\0\0TRUEVISION-XFILE.\0";

#[test]
fn tga_with_a_version_two_footer_is_recognised_whatever_its_header_says() {
    // Huffman-compressed types are named, not guessed at.
    let mut file = tga_header(32, 1, 1, 8, 0x20);
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(TGA_FOOTER);
    assert_eq!(sniff(&file), Some(FileFormat::Tga));
    assert!(matches!(decode(&file), Err(Error::Unsupported { .. })));
    // A header no TGA could have.
    let mut file = tga_header(2, 0, 0, 24, 0x20);
    file.extend_from_slice(TGA_FOOTER);
    assert!(matches!(decode(&file), Err(Error::Malformed { .. })));
    // Without the footer the same header is not a TGA at all.
    assert_eq!(sniff(&tga_header(32, 1, 1, 8, 0x20)), None);
}

#[test]
fn tga_sixteen_bit_alpha_and_all_zero_alpha() {
    // 16-bit with one attribute bit: the bit is the alpha.
    let mut file = tga_header(2, 2, 1, 16, 0x21);
    file.extend_from_slice(&[0x1F, 0x00, 0x1F, 0x80]);
    let image = decode(&file).unwrap();
    assert_eq!(image.pixel(0, 0)[3], 0.0);
    assert_eq!(image.pixel(1, 0)[3], 1.0);
    // 32-bit with every alpha byte zero is a writer that forgot alpha.
    let mut file = tga_header(2, 2, 1, 32, 0x20);
    file.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
    let image = decode(&file).unwrap();
    assert!(image.data().chunks(4).all(|p| p[3] == 255));
    // Any real alpha is kept.
    let mut file = tga_header(2, 2, 1, 32, 0x28);
    file.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 9]);
    assert_eq!(decode(&file).unwrap().data()[3], 0);
    assert!(matches!(
        encode_tga(&Image::new(1, 1, PixelFormat::R16).unwrap(), false),
        Err(Error::PixelFormat { .. })
    ));
}

// ---- BMP ----------------------------------------------------------------

fn bmp(header: &[u8], palette: &[u8], pixels: &[u8], data_offset: Option<u32>) -> Vec<u8> {
    let offset = data_offset.unwrap_or((14 + header.len() + palette.len()) as u32);
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&(offset + pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(header);
    out.extend_from_slice(palette);
    out.extend_from_slice(pixels);
    out
}

fn info40(width: i32, height: i32, bits: u16, compression: u32, used: u32) -> Vec<u8> {
    let mut h = 40u32.to_le_bytes().to_vec();
    h.extend_from_slice(&width.to_le_bytes());
    h.extend_from_slice(&height.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&bits.to_le_bytes());
    h.extend_from_slice(&compression.to_le_bytes());
    h.extend_from_slice(&[0; 4]);
    h.extend_from_slice(&[0; 8]);
    h.extend_from_slice(&used.to_le_bytes());
    h.extend_from_slice(&[0; 4]);
    h
}

const PALETTE: [u8; 16] = [0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
// BGR(X): red, green, blue, white.

#[test]
fn bmp_os2_headers_and_short_palettes() {
    // The 12-byte header: 2x1, 24 bits, no density.
    let mut header = 12u32.to_le_bytes().to_vec();
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&24u16.to_le_bytes());
    let image = decode(&bmp(&header, &[], &[3, 2, 1, 6, 5, 4, 0, 0], None)).unwrap();
    assert_eq!(image.data(), &[1, 2, 3, 255, 4, 5, 6, 255]);
    // An 8-bit file that promises 256 colours but ends the palette early.
    let file = bmp(
        &info40(2, 1, 8, 0, 0),
        &PALETTE[..8],
        &[1, 0, 0, 0],
        Some(14 + 40 + 8),
    );
    let image = decode(&file).unwrap();
    assert_eq!(&image.data()[..4], &[0, 255, 0, 255]);
    // A data offset of zero means the data follows the palette.
    let file = bmp(&info40(1, 1, 8, 0, 4), &PALETTE, &[3, 0, 0, 0], Some(0));
    assert_eq!(&decode(&file).unwrap().data()[..3], &[255, 255, 255]);
    // An index past the palette.
    let file = bmp(&info40(1, 1, 8, 0, 4), &PALETTE, &[9, 0, 0, 0], None);
    assert!(matches!(decode(&file), Err(Error::Malformed { .. })));
}

#[test]
fn bmp_bitfields_and_sixteen_bit_pixels() {
    // Plain 16-bit is 5-5-5.
    let value = (31u16 << 10) | 15;
    let file = bmp(
        &info40(1, 1, 16, 0, 0),
        &[],
        &[value.to_le_bytes()[0], value.to_le_bytes()[1], 0, 0],
        None,
    );
    let pixel = decode(&file).unwrap().data().to_vec();
    assert_eq!((pixel[0], pixel[1]), (255, 0));
    assert!((120..=130).contains(&pixel[2]));
    // Bitfields with no alpha mask and a colour mask of nothing: opaque, 0.
    let mut header = info40(1, 1, 32, 3, 0);
    for mask in [0xFF_0000u32, 0, 0xFF] {
        header.extend_from_slice(&mask.to_le_bytes());
    }
    let file = bmp(&header, &[], &[10, 20, 30, 40], None);
    assert_eq!(decode(&file).unwrap().data(), &[30, 0, 10, 255]);
    // Header sizes the format does not have, and bit counts it does not.
    let mut odd = 64u32.to_le_bytes().to_vec();
    odd.extend_from_slice(&[0; 60]);
    assert!(matches!(
        decode(&bmp(&odd, &[], &[0; 8], None)),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode(&bmp(&info40(1, 1, 12, 0, 0), &[], &[0; 8], None)),
        Err(Error::Malformed { .. })
    ));
    assert!(matches!(
        decode(&bmp(&info40(1, 1, 24, 4, 0), &[], &[0; 8], None)),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode(&bmp(&info40(1, 1, 24, 1, 0), &[], &[0; 8], None)),
        Err(Error::Malformed { .. })
    ));
    assert!(matches!(
        decode(&bmp(&info40(0, 1, 24, 0, 0), &[], &[0; 8], None)),
        Err(Error::Malformed { .. })
    ));
}

#[test]
fn bmp_run_length_streams() {
    // RLE8, 4x2: row 0 (bottom): run of 4 index 1. Row 1: literal 3 (index
    // 2, 3, 1) padded, delta over one pixel then absolute run, end.
    let rle8 = [
        4, 1, 0, 0, // four of index 1, end of line
        0, 3, 2, 3, 1, 0, // literal of three, padded to even
        0, 0, // end of line
        0, 1, // end of bitmap
    ];
    let file = bmp(&info40(4, 2, 8, 1, 4), &PALETTE, &rle8, None);
    let image = decode(&file).unwrap();
    // The first RLE row is the bottom row of the picture.
    assert_eq!(&image.row(1)[..4], &[0, 255, 0, 255]);
    assert_eq!(&image.row(0)[..4], &[0, 0, 255, 255]);
    // A literal of four indices needs no padding byte.
    let even = [0, 4, 3, 1, 2, 0, 0, 0];
    let file = bmp(&info40(4, 1, 8, 1, 4), &PALETTE, &even, None);
    assert_eq!(
        decode(&file).unwrap().data(),
        &[
            255, 255, 255, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 0, 0, 255
        ]
    );
    // RLE4: a run of four alternating nibbles, and a literal of five.
    let rle4 = [4, 0x12, 0, 5, 0x12, 0x30, 0x10, 0, 0, 0, 0, 1];
    let file = bmp(&info40(4, 2, 4, 2, 4), &PALETTE, &rle4, None);
    let image = decode(&file).unwrap();
    assert_eq!(image.width(), 4);
    // A delta moves right and up without painting.
    let delta = [0, 2, 1, 1, 1, 3, 0, 1];
    let file = bmp(&info40(4, 2, 8, 1, 4), &PALETTE, &delta, None);
    assert_eq!(&decode(&file).unwrap().row(0)[4..8], &[255, 255, 255, 255]);
    // Top-down run-length is not a thing, and a stream that stops is cut off.
    assert!(matches!(
        decode(&bmp(&info40(4, -2, 8, 1, 4), &PALETTE, &rle8, None)),
        Err(Error::Malformed { .. })
    ));
    assert!(matches!(
        decode(&bmp(&info40(4, 2, 8, 1, 4), &PALETTE, &rle8[..5], None)),
        Err(Error::Truncated { .. })
    ));
    // An index outside the palette.
    let file = bmp(&info40(4, 2, 8, 1, 4), &PALETTE, &[1, 9, 0, 1], None);
    assert!(matches!(decode(&file), Err(Error::Malformed { .. })));
    assert!(matches!(
        encode_bmp(&Image::new(1, 1, PixelFormat::Rg8).unwrap()),
        Err(Error::PixelFormat { .. })
    ));
}
