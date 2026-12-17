//! The image type, its views, and what every error says.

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

use renew_image::{Error, FileFormat, Image, PixelFormat};

fn ramp(width: u32, height: u32) -> Image {
    let data: Vec<u8> = (0..width * height * 4).map(|v| v as u8).collect();
    Image::from_raw(width, height, PixelFormat::Rgba8, true, data).unwrap()
}

#[test]
fn a_buffer_of_the_wrong_length_is_refused_with_both_lengths() {
    assert_eq!(
        Image::from_raw(2, 2, PixelFormat::Rgba8, false, vec![0; 15]).unwrap_err(),
        Error::DataLength {
            expected: 16,
            found: 15
        }
    );
    assert_eq!(
        Image::from_f32(2, 1, &[0.0; 7]).unwrap_err(),
        Error::DataLength {
            expected: 8,
            found: 7
        }
    );
    assert_eq!(
        Image::new(0, 4, PixelFormat::R8).unwrap_err(),
        Error::ZeroExtent {
            width: 0,
            height: 4
        }
    );
    // Float images are linear whatever the caller said.
    let float = Image::from_raw(1, 1, PixelFormat::Rgba32F, true, vec![0; 16]).unwrap();
    assert!(!float.is_srgb());
}

#[test]
fn rows_and_pixels_are_read_and_written_in_range_only() {
    let mut image = ramp(3, 2);
    assert_eq!(image.rows().count(), 2);
    assert_eq!(image.rows().next().unwrap(), &image.data()[..12]);
    assert_eq!(image.row(1), &image.data()[12..24]);
    assert_eq!(image.row(2), &[] as &[u8]);
    assert_eq!(image.row_mut(2), &mut [] as &mut [u8]);
    image.row_mut(0)[0] = 255;
    assert_eq!(image.pixel(0, 0)[0], 1.0);
    // Out of range reads are transparent black, on either axis.
    assert_eq!(image.pixel(3, 0), [0.0; 4]);
    assert_eq!(image.pixel(0, 2), [0.0; 4]);
    // Out of range writes change nothing.
    let before = image.data().to_vec();
    image.set_pixel(3, 0, [1.0; 4]);
    image.set_pixel(0, 2, [1.0; 4]);
    assert_eq!(image.data(), &before[..]);
    image.set_pixel(2, 1, [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(&image.data()[20..24], &[0, 255, 0, 255]);
    image.set_srgb(false);
    assert!(!image.is_srgb());
    assert_eq!(image.stride(), 12);
    image.data_mut()[1] = 7;
    assert_eq!(image.into_raw()[1], 7);
}

#[test]
fn views_clip_to_their_rectangle() {
    let image = ramp(4, 3);
    assert!(image.view_rect(0, 0, 0, 1).is_err());
    assert!(image.view_rect(3, 0, 2, 1).is_err());
    assert!(image.view_rect(0, 2, 1, 2).is_err());
    assert!(image.view_rect(u32::MAX, 0, 2, 1).is_err());
    let view = image.view_rect(1, 1, 2, 2).unwrap();
    assert_eq!((view.width(), view.height(), view.origin()), (2, 2, (1, 1)));
    assert_eq!(view.format(), PixelFormat::Rgba8);
    assert!(view.is_srgb());
    assert_eq!(view.row(0), &image.data()[20..28]);
    assert_eq!(view.row(2), &[] as &[u8]);
    assert_eq!(view.rows().count(), 2);
    assert_eq!(view.pixel(0, 0), image.pixel(1, 1));
    assert_eq!(view.pixel(2, 0), [0.0; 4]);
    assert_eq!(view.pixel(0, 2), [0.0; 4]);
    let copy = view.to_image();
    assert_eq!((copy.width(), copy.height()), (2, 2));
    assert_eq!(copy.row(1), &image.data()[36..44]);
    assert_eq!(image.view().to_image(), image);
}

#[test]
fn widening_to_rgba8_and_floats_fills_missing_channels() {
    let grey = Image::from_raw(1, 1, PixelFormat::R8, false, vec![128]).unwrap();
    let rgba = grey.to_rgba8();
    assert_eq!(rgba.format(), PixelFormat::Rgba8);
    assert!(rgba.is_srgb());
    let floats = grey.to_linear_f32();
    assert_eq!(floats.len(), 4);
    assert!((floats[0] - 128.0 / 255.0).abs() < 0.01);
    assert_eq!(floats[3], 1.0);
    assert_eq!(
        Image::new(1, 1, PixelFormat::Rgba8)
            .unwrap()
            .to_linear_f32()
            .len(),
        4
    );
}

#[test]
fn every_error_says_what_went_wrong() {
    let cases = [
        (Error::UnknownFormat, "not in any supported"),
        (
            Error::Truncated {
                format: FileFormat::Bmp,
                at: 9,
            },
            "Bmp file ends at byte 9",
        ),
        (
            Error::Malformed {
                format: FileFormat::Tga,
                what: "colour map",
            },
            "malformed: colour map",
        ),
        (
            Error::Unsupported {
                format: FileFormat::Exr,
                what: "tiles",
            },
            "unsupported feature: tiles",
        ),
        (
            Error::ZeroExtent {
                width: 0,
                height: 2,
            },
            "0x2 has no pixels",
        ),
        (
            Error::TooLarge {
                width: 9,
                height: 8,
            },
            "9x8 is past",
        ),
        (
            Error::DataLength {
                expected: 4,
                found: 3,
            },
            "need 4 bytes and 3 arrived",
        ),
        (Error::OutOfBounds, "does not lie inside"),
        (Error::SizeMismatch, "do not share dimensions"),
        (
            Error::PixelFormat {
                format: PixelFormat::R16,
                operation: "blur",
            },
            "blur does not accept R16",
        ),
        (Error::AtlasFull, "largest atlas"),
        (
            Error::Png(renew_png::decode::DecodeError::NotAPng),
            "PNG could not be read",
        ),
        (
            Error::PngEncode(renew_png::EncodeError::ZeroExtent {
                width: 0,
                height: 0,
            }),
            "PNG could not be written",
        ),
        (
            Error::Jpeg(renew_jpeg::Error::NotAJpeg),
            "JPEG could not be read",
        ),
    ];
    for (error, wanted) in cases {
        let text = error.to_string();
        assert!(text.contains(wanted), "{text:?} lacks {wanted:?}");
    }
    let converted: Error = renew_png::decode::DecodeError::NotAPng.into();
    assert_eq!(
        converted,
        Error::Png(renew_png::decode::DecodeError::NotAPng)
    );
    let converted: Error = renew_jpeg::Error::NotAJpeg.into();
    assert_eq!(converted, Error::Jpeg(renew_jpeg::Error::NotAJpeg));
    let converted: Error = renew_png::EncodeError::ZeroExtent {
        width: 1,
        height: 0,
    }
    .into();
    assert!(matches!(converted, Error::PngEncode(_)));
    let boxed: Box<dyn std::error::Error> = Box::new(Error::OutOfBounds);
    assert_eq!(
        boxed.to_string(),
        "the rectangle does not lie inside the image"
    );
}
