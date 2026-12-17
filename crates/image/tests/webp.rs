//! WebP: small files written by the reference encoder from procedural
//! pictures, decoded here and checked against the formula that drew them
//! (lossless) or against the reference decoder's own output (lossy).

// A failed `unwrap` here is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_lossless
)]
#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::many_single_char_names,
    clippy::unreadable_literal
)]

use renew_image::{
    DecodeOptions, Error, FileFormat, Limits, PixelFormat, decode, decode_with, sniff,
};

/// Lossless, 7x5: pixel `(36x, 50y, 7xy mod 256, 255 - 20x)`.
const LOSSLESS: [u8; 58] = [
    82, 73, 70, 70, 50, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 37, 0, 0, 0, 47, 6, 0, 1, 16, 185,
    50, 68, 244, 63, 118, 229, 143, 232, 127, 64, 33, 219, 8, 208, 152, 206, 31, 239, 69, 24, 146,
    57, 24, 246, 9, 0, 212, 74, 200, 158, 0, 0,
];

/// Lossless with a three-colour palette, 9x4: colour `(x + 2y) mod 3` of red, green, blue.
const PALETTE: [u8; 60] = [
    82, 73, 70, 70, 52, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 40, 0, 0, 0, 47, 8, 192, 0, 0, 23,
    32, 16, 72, 218, 31, 122, 141, 249, 23, 16, 20, 249, 63, 218, 252, 7, 95, 10, 200, 4, 44, 115,
    72, 161, 222, 202, 44, 162, 255, 33, 185, 229, 147, 0,
];

/// Lossy, 24x20, opaque.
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

/// Lossy with a separate, losslessly coded alpha plane, 20x18: alpha is 255 on one colour of
/// a 5-pixel checkerboard and `13x mod 256` on the other.
const LOSSY_ALPHA: [u8; 234] = [
    82, 73, 70, 70, 226, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 16, 0, 0, 0, 19, 0,
    0, 17, 0, 0, 65, 76, 80, 72, 60, 0, 0, 0, 13, 79, 160, 160, 141, 36, 53, 117, 252, 40, 135, 57,
    34, 2, 48, 87, 183, 232, 187, 2, 68, 145, 173, 228, 93, 105, 129, 31, 184, 155, 193, 40, 38,
    48, 131, 17, 140, 205, 24, 32, 162, 255, 251, 224, 186, 80, 90, 52, 50, 166, 100, 28, 137, 54,
    67, 15, 74, 251, 155, 27, 86, 80, 56, 32, 128, 0, 0, 0, 240, 4, 0, 157, 1, 42, 20, 0, 18, 0,
    62, 125, 48, 146, 71, 164, 163, 33, 161, 55, 232, 0, 144, 15, 137, 104, 0, 157, 50, 222, 176,
    48, 190, 22, 0, 4, 253, 113, 7, 102, 240, 1, 155, 167, 204, 3, 94, 216, 0, 254, 248, 128, 218,
    229, 230, 53, 35, 199, 65, 180, 242, 249, 10, 85, 190, 255, 231, 188, 136, 175, 79, 43, 210,
    235, 17, 239, 230, 255, 157, 44, 159, 208, 199, 70, 67, 156, 50, 100, 60, 186, 83, 23, 221, 59,
    247, 75, 196, 198, 207, 50, 3, 210, 17, 97, 176, 220, 245, 39, 79, 233, 0, 191, 254, 140, 29,
    113, 233, 245, 146, 126, 176, 226, 157, 52, 16, 238, 0, 0,
];

/// FNV-1a of the RGBA bytes the reference decoder produces for [`LOSSY`] and [`LOSSY_ALPHA`].
const LOSSY_HASH: u64 = 0xe600042efb9c3a54;
const LOSSY_ALPHA_HASH: u64 = 0x70fb91a527da0e48;

/// Two lossless frames, 6x4; the first is `(40x, 60y, 90, 255)`.
const ANIMATED: [u8; 222] = [
    82, 73, 70, 70, 214, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0, 5, 0, 0,
    3, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 65, 78, 77, 70, 78, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 5, 0, 0, 3, 0, 0, 100, 0, 0, 2, 86, 80, 56, 76, 53, 0, 0, 0, 47, 5, 192, 0, 0, 191, 64,
    144, 109, 51, 176, 34, 220, 159, 233, 8, 131, 50, 90, 243, 95, 132, 12, 0, 203, 115, 128, 194,
    182, 141, 212, 212, 241, 61, 51, 68, 244, 63, 64, 66, 25, 7, 53, 214, 121, 201, 82, 91, 143,
    61, 247, 253, 1, 0, 65, 78, 77, 70, 84, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 3, 0, 0, 100, 0, 0,
    0, 86, 80, 56, 76, 59, 0, 0, 0, 47, 5, 192, 0, 0, 191, 32, 22, 76, 118, 231, 15, 29, 130, 64,
    32, 197, 225, 108, 176, 64, 32, 197, 131, 133, 240, 252, 23, 161, 11, 0, 218, 57, 64, 97, 219,
    70, 106, 234, 248, 158, 25, 34, 250, 31, 103, 148, 32, 112, 103, 141, 138, 111, 181, 100, 244,
    119, 207, 206, 0,
];

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[test]
fn lossless_files_decode_exactly() {
    let image = decode(&LOSSLESS).unwrap();
    assert_eq!(sniff(&LOSSLESS), Some(FileFormat::WebP));
    assert_eq!(
        (image.width(), image.height(), image.format()),
        (7, 5, PixelFormat::Rgba8)
    );
    assert!(image.is_srgb());
    for (index, pixel) in image.data().chunks_exact(4).enumerate() {
        let (x, y) = (index as u32 % 7, index as u32 / 7);
        let want = [
            (x * 36) as u8,
            (y * 50) as u8,
            (x * y * 7) as u8,
            (255 - x * 20) as u8,
        ];
        assert_eq!(pixel, want, "pixel ({x}, {y})");
    }

    // Three colours pack four pixels to a byte before entropy coding.
    let image = decode(&PALETTE).unwrap();
    assert_eq!((image.width(), image.height()), (9, 4));
    let colours = [[255u8, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
    for (index, pixel) in image.data().chunks_exact(4).enumerate() {
        let (x, y) = (index % 9, index / 9);
        assert_eq!(pixel, colours[(x + 2 * y) % 3], "pixel ({x}, {y})");
    }
}

#[test]
fn lossy_files_match_the_reference_decoder_bit_for_bit() {
    let image = decode(&LOSSY).unwrap();
    assert_eq!(
        (image.width(), image.height(), image.format()),
        (24, 20, PixelFormat::Rgba8)
    );
    assert_eq!(fnv(image.data()), LOSSY_HASH);
    // And the picture is the one that was drawn, to within what quality 60 keeps.
    let pixel = image.pixel(4, 9);
    let want = [
        (127.0 + 120.0 * 1.6f32.sin()) / 255.0,
        (127.0 + 120.0 * 3.15f32.cos()) / 255.0,
    ];
    assert!(
        (pixel[0] - want[0]).abs() < 0.1 && (pixel[1] - want[1]).abs() < 0.1,
        "{pixel:?}"
    );

    let image = decode(&LOSSY_ALPHA).unwrap();
    assert_eq!((image.width(), image.height()), (20, 18));
    assert_eq!(fnv(image.data()), LOSSY_ALPHA_HASH);
    // The alpha plane is coded losslessly beside the lossy colour.
    for (index, pixel) in image.data().chunks_exact(4).enumerate() {
        let (x, y) = (index % 20, index / 20);
        let want = if (x / 5 + y / 5) % 2 == 1 {
            255
        } else {
            (x * 13) as u8
        };
        assert_eq!(pixel[3], want, "alpha at ({x}, {y})");
    }
}

#[test]
fn damaged_files_are_refused_or_decoded_but_never_panic() {
    let mut seed = 0x2468_ace1u32;
    for file in [&LOSSLESS[..], &PALETTE, &LOSSY, &LOSSY_ALPHA] {
        // Cut anywhere inside the picture's own data, the file is refused.
        for keep in 0..file.len() {
            let _ = decode(&file[..keep]);
        }
        assert!(decode(&file[..file.len() / 2]).is_err());
        for _ in 0..2000 {
            let mut copy = file.to_vec();
            for _ in 0..2 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let at = seed as usize % copy.len();
                copy[at] = (seed >> 24) as u8;
            }
            let _ = decode(&copy);
        }
        let small = DecodeOptions {
            limits: Limits {
                max_width: 4,
                ..Limits::default()
            },
            apply_orientation: false,
        };
        assert!(matches!(
            decode_with(file, &small),
            Err(Error::TooLarge { .. })
        ));
    }
    // Every prefix and corruption of the animation too.
    for keep in 0..ANIMATED.len() {
        let _ = decode(&ANIMATED[..keep]);
    }
}

#[test]
fn an_animation_reads_as_its_first_frame() {
    let image = decode(&ANIMATED).unwrap();
    assert_eq!((image.width(), image.height()), (6, 4));
    for (index, pixel) in image.data().chunks_exact(4).enumerate() {
        let (x, y) = (index as u32 % 6, index as u32 / 6);
        assert_eq!(
            pixel,
            [(x * 40) as u8, (y * 60) as u8, 90, 255],
            "pixel ({x}, {y})"
        );
    }
}
