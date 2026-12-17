//! Operations at their edges: every orientation, every filter, the
//! channel selectors, and the refusals.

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

use renew_image::ops::{
    self, Channel, Edge, Filter, ResizeOptions, alpha_coverage, blit, mip_level_count,
};
use renew_image::{Error, Image, PixelFormat};

/// An R8 image whose pixel at (x, y) is `y * 16 + x`.
fn labelled(width: u32, height: u32) -> Image {
    let data: Vec<u8> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (y * 16 + x) as u8))
        .collect();
    Image::from_raw(width, height, PixelFormat::R8, false, data).unwrap()
}

fn at(image: &Image, x: u32, y: u32) -> u8 {
    image.row(y)[x as usize]
}

#[test]
fn every_exif_orientation_is_undone_exactly() {
    // Stored image is 3 wide and 2 tall; `displayed` is what orient returns.
    let stored = labelled(3, 2);
    let (sw, sh) = (3u32, 2u32);
    let same = |k: u8| ops::orient(&stored, k);
    for k in [0u8, 1, 9, 200] {
        assert_eq!(same(k), stored, "orientation {k} leaves the image alone");
    }
    // Same-shape orientations.
    let flipped = same(2);
    let turned = same(3);
    let upside = same(4);
    for y in 0..sh {
        for x in 0..sw {
            assert_eq!(at(&flipped, x, y), at(&stored, sw - 1 - x, y));
            assert_eq!(at(&turned, x, y), at(&stored, sw - 1 - x, sh - 1 - y));
            assert_eq!(at(&upside, x, y), at(&stored, x, sh - 1 - y));
        }
    }
    // The four that swap width and height.
    let (transposed, clockwise, transverse, anticlockwise) = (same(5), same(6), same(7), same(8));
    for image in [&transposed, &clockwise, &transverse, &anticlockwise] {
        assert_eq!((image.width(), image.height()), (sh, sw));
    }
    for y in 0..sw {
        for x in 0..sh {
            assert_eq!(at(&transposed, x, y), at(&stored, y, x), "5");
            assert_eq!(at(&clockwise, x, y), at(&stored, y, sh - 1 - x), "6");
            assert_eq!(
                at(&transverse, x, y),
                at(&stored, sw - 1 - y, sh - 1 - x),
                "7"
            );
            assert_eq!(at(&anticlockwise, x, y), at(&stored, sw - 1 - y, x), "8");
        }
    }
}

#[test]
fn blit_clips_and_converts() {
    let mut target = Image::new(4, 4, PixelFormat::R8).unwrap();
    let source = Image::from_raw(2, 2, PixelFormat::R8, false, vec![1, 2, 3, 4]).unwrap();
    blit(&mut target, &source, 3, 3);
    assert_eq!(at(&target, 3, 3), 1);
    // Entirely off to the left, above, below.
    blit(&mut target, &source, -2, 0);
    blit(&mut target, &source, 0, -5);
    blit(&mut target, &source, 1, 4);
    assert_eq!(at(&target, 0, 0), 0);
    // Partly off the top-left: only the bottom-right source pixel lands.
    blit(&mut target, &source, -1, -1);
    assert_eq!(at(&target, 0, 0), 4);
    // A source in another format is converted to the target's.
    let rgba = Image::from_raw(1, 1, PixelFormat::Rgba8, false, vec![255, 255, 255, 255]).unwrap();
    blit(&mut target, &rgba, 2, 0);
    assert_eq!(at(&target, 2, 0), 255);
    let crop = ops::crop(&target, 3, 3, 1, 1).unwrap();
    assert_eq!(at(&crop, 0, 0), 1);
    assert_eq!(
        ops::crop(&target, 3, 3, 2, 1).unwrap_err(),
        Error::OutOfBounds
    );
}

#[test]
fn every_filter_keeps_flat_colour_flat_in_both_directions() {
    let flat = Image::from_raw(6, 6, PixelFormat::R8, false, vec![100; 36]).unwrap();
    for filter in [
        Filter::Box,
        Filter::Bilinear,
        Filter::Bicubic,
        Filter::Lanczos3,
    ] {
        for (w, h) in [(3, 3), (13, 9), (6, 6), (1, 1)] {
            for edge in [Edge::Clamp, Edge::Wrap] {
                let options = ResizeOptions {
                    filter,
                    edge,
                    ..ResizeOptions::default()
                };
                let out = ops::resize_with(&flat, w, h, &options).unwrap();
                assert_eq!((out.width(), out.height()), (w, h));
                assert!(
                    out.data().iter().all(|v| v.abs_diff(100) <= 1),
                    "{filter:?} {edge:?} {w}x{h}"
                );
            }
        }
    }
    // The same size returns the image itself.
    assert_eq!(ops::resize(&flat, 6, 6, Filter::Lanczos3).unwrap(), flat);
    assert!(ops::resize(&flat, 0, 6, Filter::Box).is_err());
}

#[test]
fn box_filtering_a_half_pixel_shift_still_finds_a_pixel() {
    // A box filter of half-width one half sampled exactly between two
    // source pixels reaches neither: the nearest pixel stands in.
    let gradient = labelled(4, 1);
    let up = ops::resize_with(
        &gradient,
        8,
        1,
        &ResizeOptions {
            filter: Filter::Box,
            linear_light: false,
            ..ResizeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(up.data(), &[0, 0, 1, 1, 2, 2, 3, 3]);
}

#[test]
fn channels_are_picked_inverted_and_filled() {
    let source = Image::from_raw(1, 1, PixelFormat::Rgba8, false, vec![10, 20, 30, 40]).unwrap();
    let all = [
        Channel::R,
        Channel::G,
        Channel::B,
        Channel::A,
        Channel::Zero,
        Channel::One,
        Channel::InvR,
        Channel::InvG,
        Channel::InvB,
        Channel::InvA,
    ];
    let expected = [10, 20, 30, 40, 0, 255, 245, 235, 225, 215];
    for (channel, want) in all.into_iter().zip(expected) {
        let out = ops::pack_channels(
            [Some((&source, channel)), None, None, None],
            [0.0; 4],
            PixelFormat::R8,
        )
        .unwrap();
        assert_eq!(out.data(), &[want], "{channel:?}");
    }
    let swizzled = ops::swizzle(
        &source,
        [Channel::A, Channel::B, Channel::G, Channel::R],
        PixelFormat::Rgba8,
    );
    assert_eq!(swizzled.data(), &[40, 30, 20, 10]);
    // No sources at all, and sources of different sizes.
    assert_eq!(
        ops::pack_channels([None, None, None, None], [0.0; 4], PixelFormat::R8).unwrap_err(),
        Error::ZeroExtent {
            width: 0,
            height: 0
        }
    );
    let big = Image::new(2, 1, PixelFormat::R8).unwrap();
    assert_eq!(
        ops::pack_channels(
            [
                Some((&source, Channel::R)),
                Some((&big, Channel::R)),
                None,
                None
            ],
            [0.0; 4],
            PixelFormat::Rgba8
        )
        .unwrap_err(),
        Error::SizeMismatch
    );
}

#[test]
fn conversion_between_every_pair_of_formats_keeps_the_picture() {
    let formats = [
        PixelFormat::R8,
        PixelFormat::Rg8,
        PixelFormat::Rgba8,
        PixelFormat::R16,
        PixelFormat::Rgba16,
        PixelFormat::Rgba32F,
    ];
    let source = Image::from_raw(
        2,
        1,
        PixelFormat::Rgba8,
        true,
        vec![200, 200, 200, 128, 50, 50, 50, 255],
    )
    .unwrap();
    for format in formats {
        for srgb in [false, true] {
            let there = ops::convert(&source, format, srgb);
            assert_eq!(
                (there.width(), there.height(), there.format()),
                (2, 1, format)
            );
            let back = ops::convert(&there, PixelFormat::Rgba8, true);
            // Grey in, grey out, whatever the detour.
            for pixel in back.data().chunks(4) {
                assert!(pixel[0].abs_diff(pixel[1]) <= 1 && pixel[1].abs_diff(pixel[2]) <= 1);
            }
            assert!(back.data()[0].abs_diff(200) <= 2, "{format:?} {srgb}");
        }
    }
    let linear = ops::to_linear(&source);
    assert!(!linear.is_srgb());
    assert!(linear.data()[0] < 200);
    assert!(ops::to_srgb(&linear).data()[0].abs_diff(200) <= 1);
    let grey = Image::from_raw(1, 1, PixelFormat::R8, false, vec![9]).unwrap();
    assert_eq!(ops::premultiply(&grey), grey);
    assert_eq!(ops::unpremultiply(&grey), grey);
    let translucent =
        Image::from_raw(1, 1, PixelFormat::Rgba8, false, vec![200, 100, 50, 0]).unwrap();
    assert_eq!(&ops::unpremultiply(&translucent).data()[..3], &[0, 0, 0]);
    let half = Image::from_raw(1, 1, PixelFormat::Rgba8, false, vec![200, 100, 50, 128]).unwrap();
    let there = ops::premultiply(&half);
    assert!(there.data()[0] < 110);
    assert!(ops::unpremultiply(&there).data()[0].abs_diff(200) <= 3);
}

#[test]
fn mip_helpers_cover_the_degenerate_cases() {
    assert_eq!(mip_level_count(0, 0), 0);
    assert_eq!(mip_level_count(1, 1), 1);
    assert_eq!(mip_level_count(256, 16), 9);
    // No alpha channel: everything is covered.
    assert_eq!(alpha_coverage(&labelled(2, 2), 0.5), 1.0);
    let rgba = Image::from_raw(
        2,
        1,
        PixelFormat::Rgba8,
        false,
        vec![0, 0, 0, 255, 0, 0, 0, 0],
    )
    .unwrap();
    assert_eq!(alpha_coverage(&rgba, 0.5), 0.5);
}

#[test]
fn cube_and_sphere_operations_refuse_what_does_not_fit() {
    let sky = Image::from_f32(64, 32, &vec![0.5; 64 * 32 * 4]).unwrap();
    // A large environment is filtered down before it is sampled.
    let faces = ops::equirect_to_cube(&sky, 4).unwrap();
    assert!(faces.iter().all(|f| (f.width(), f.height()) == (4, 4)));
    let mut odd = faces.clone();
    odd[3] = Image::from_f32(2, 2, &[0.5; 16]).unwrap();
    assert_eq!(
        ops::cube_to_equirect(&odd, 8, 4).unwrap_err(),
        Error::SizeMismatch
    );
    let mut other = faces.clone();
    other[2] = faces[2].to_rgba8();
    assert_eq!(
        ops::cube_to_equirect(&other, 8, 4).unwrap_err(),
        Error::SizeMismatch
    );
    let sh = ops::sh9_from_equirect(&sky);
    // A uniform sky of 0.5 has an ambient term and nothing else.
    assert!((ops::sh9_radiance(&sh, [0.0, 1.0, 0.0])[0] - 0.5).abs() < 0.02);
    assert!(
        (ops::sh9_irradiance(&sh, [0.0, 1.0, 0.0])[0] - 0.5 * std::f32::consts::PI).abs() < 0.05
    );
}
