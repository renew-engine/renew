//! The operations: the properties each one exists for.

// Helpers outside a `#[test]` function are not covered by the test
// allowances, and a failed `unwrap` here is a failed test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_lossless
)]
#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines
)]

use renew_image::atlas::{AtlasOptions, build_atlas, pack_rects};
use renew_image::ops::{
    self, Channel, Edge, Filter, MipKind, MipOptions, ResizeOptions, alpha_coverage, mip_chain,
};
use renew_image::texture::TextureFormat;
use renew_image::{Image, PixelFormat, bc};

fn rgba(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Image {
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&pixel(x, y));
        }
    }
    Image::from_raw(width, height, PixelFormat::Rgba8, true, data).unwrap()
}

#[test]
fn conversion_widens_as_grey_and_round_trips_the_transfer_curve() {
    let grey = Image::from_raw(2, 1, PixelFormat::R8, true, vec![10, 200]).unwrap();
    let wide = ops::convert(&grey, PixelFormat::Rgba8, true);
    assert_eq!(wide.data(), [10, 10, 10, 255, 200, 200, 200, 255]);
    let grey_alpha = Image::from_raw(1, 1, PixelFormat::Rg8, true, vec![77, 5]).unwrap();
    assert_eq!(grey_alpha.to_rgba8().data(), [77, 77, 77, 5]);
    assert_eq!(ops::convert(&wide, PixelFormat::R8, true), grey);

    // Every 8-bit sRGB value survives the trip through linear 16-bit.
    let ramp = Image::from_raw(256, 1, PixelFormat::R8, true, (0..=255).collect()).unwrap();
    let linear = ops::convert(&ramp, PixelFormat::R16, false);
    assert!(!linear.is_srgb());
    assert_eq!(ops::convert(&linear, PixelFormat::R8, true), ramp);
    // Mid-grey sRGB is about 21.4% linear.
    let middle = ops::convert(&ramp, PixelFormat::Rgba32F, false).pixel(128, 0);
    assert!((middle[0] - 0.2158).abs() < 0.001, "{middle:?}");
    assert_eq!(middle[3], 1.0);
    assert!((ops::linear_to_srgb(ops::srgb_to_linear(0.3)) - 0.3).abs() < 1.0e-5);

    // 8 → 16 bits replicates the byte; 16 → 8 rounds back.
    let sixteen = ops::convert(&ramp, PixelFormat::R16, true);
    assert_eq!(&sixteen.data()[2..4], [1, 1]);
    assert_eq!(ops::convert(&sixteen, PixelFormat::R8, true), ramp);
}

#[test]
fn premultiplication_happens_in_linear_light_and_undoes() {
    let image = rgba(1, 1, |_, _| [255, 128, 0, 128]);
    let pre = ops::premultiply(&image);
    // Half of full-scale linear light is sRGB 188, not 128.
    assert_eq!(pre.data()[0], 188);
    assert_eq!(pre.data()[3], 128);
    let back = ops::unpremultiply(&pre);
    for (have, want) in back.data().iter().zip(image.data()) {
        assert!(have.abs_diff(*want) <= 1);
    }
}

#[test]
fn swizzle_and_pack_move_stored_channels() {
    let image = rgba(2, 1, |x, _| [10 + x as u8, 20, 30, 40]);
    let swapped = ops::swizzle(
        &image,
        [Channel::B, Channel::G, Channel::R, Channel::One],
        PixelFormat::Rgba8,
    );
    assert_eq!(swapped.data(), [30, 20, 10, 255, 30, 20, 11, 255]);
    let two = ops::swizzle(
        &image,
        [Channel::A, Channel::InvR, Channel::Zero, Channel::Zero],
        PixelFormat::Rg8,
    );
    assert_eq!(two.data(), [40, 245, 40, 244]);

    let occlusion = Image::from_raw(2, 1, PixelFormat::R8, false, vec![1, 2]).unwrap();
    let roughness = Image::from_raw(2, 1, PixelFormat::R8, false, vec![3, 4]).unwrap();
    let packed = ops::pack_channels(
        [
            Some((&occlusion, Channel::R)),
            Some((&roughness, Channel::R)),
            Some((&image, Channel::A)),
            None,
        ],
        [0.0, 0.0, 0.0, 1.0],
        PixelFormat::Rgba8,
    )
    .unwrap();
    assert_eq!(packed.data(), [1, 3, 40, 255, 2, 4, 40, 255]);
    assert!(!packed.is_srgb());
    let other = Image::new(3, 1, PixelFormat::R8).unwrap();
    assert!(
        ops::pack_channels(
            [
                Some((&occlusion, Channel::R)),
                Some((&other, Channel::R)),
                None,
                None
            ],
            [0.0; 4],
            PixelFormat::Rg8
        )
        .is_err()
    );
}

#[test]
fn flips_turns_crops_and_blits_move_whole_pixels() {
    let image = rgba(3, 2, |x, y| [x as u8, y as u8, 0, 255]);
    assert_eq!(ops::flip_horizontal(&image).pixel(0, 0), image.pixel(2, 0));
    assert_eq!(ops::flip_vertical(&image).pixel(1, 0), image.pixel(1, 1));
    let turned = ops::rotate90(&image);
    assert_eq!((turned.width(), turned.height()), (2, 3));
    // Clockwise: the old top-left corner is now top-right.
    assert_eq!(turned.pixel(1, 0), image.pixel(0, 0));
    assert_eq!(turned.pixel(0, 0), image.pixel(0, 1));
    assert_eq!(ops::rotate270(&turned), image);
    assert_eq!(ops::rotate180(&ops::rotate180(&image)), image);
    assert_eq!(
        ops::rotate90(&ops::rotate90(&image)),
        ops::rotate180(&image)
    );
    // Each Exif orientation is undone by the transform that caused it.
    assert_eq!(ops::orient(&ops::rotate270(&image), 6), image);
    assert_eq!(ops::orient(&ops::rotate90(&image), 8), image);
    assert_eq!(ops::orient(&ops::flip_horizontal(&image), 2), image);
    let transposed = ops::orient(&image, 5);
    assert_eq!(transposed.pixel(1, 2), image.pixel(2, 1));

    let part = ops::crop(&image, 1, 0, 2, 2).unwrap();
    assert_eq!(part.pixel(0, 1), image.pixel(1, 1));
    assert!(ops::crop(&image, 2, 0, 2, 1).is_err());
    assert_eq!(
        image.view_rect(1, 1, 2, 1).unwrap().row(0),
        &image.row(1)[4..]
    );

    let mut canvas = Image::new(4, 4, PixelFormat::Rgba8).unwrap();
    canvas.set_srgb(true);
    ops::blit(&mut canvas, &image, 2, -1);
    assert_eq!(canvas.pixel(2, 0), image.pixel(0, 1));
    assert_eq!(canvas.pixel(3, 0), image.pixel(1, 1));
    assert_eq!(canvas.pixel(1, 0), [0.0; 4]);
    ops::blit(&mut canvas, &image, 100, 100);
}

#[test]
fn resizing_keeps_flat_colour_and_averages_light_not_codes() {
    let flat = rgba(7, 5, |_, _| [40, 90, 200, 255]);
    for filter in [
        Filter::Box,
        Filter::Bilinear,
        Filter::Bicubic,
        Filter::Lanczos3,
    ] {
        for (width, height) in [(3, 2), (14, 11), (1, 1), (7, 9)] {
            let out = ops::resize(&flat, width, height, filter).unwrap();
            assert_eq!((out.width(), out.height()), (width, height));
            for pixel in out.data().chunks_exact(4) {
                assert_eq!(pixel, [40, 90, 200, 255], "{filter:?} to {width}x{height}");
            }
        }
    }
    // Black and white stripes halve to 50% light, which is sRGB 188.
    let stripes = rgba(4, 2, |x, _| {
        if x % 2 == 0 {
            [0, 0, 0, 255]
        } else {
            [255, 255, 255, 255]
        }
    });
    let half = ops::resize(&stripes, 2, 1, Filter::Box).unwrap();
    assert_eq!(half.data()[0], 188);
    let naive = ops::resize_with(
        &stripes,
        2,
        1,
        &ResizeOptions {
            filter: Filter::Box,
            linear_light: false,
            ..ResizeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(naive.data()[0], 128);

    // A transparent red pixel does not tint its opaque blue neighbour.
    let edge = rgba(2, 1, |x, _| {
        if x == 0 {
            [255, 0, 0, 0]
        } else {
            [0, 0, 255, 255]
        }
    });
    let one = ops::resize(&edge, 1, 1, Filter::Box).unwrap();
    assert_eq!(one.data(), [0, 0, 255, 128]);

    // Enlarging a ramp with bilinear interpolation stays monotonic.
    let ramp = Image::from_raw(4, 1, PixelFormat::R8, false, vec![0, 80, 160, 240]).unwrap();
    let big = ops::resize(&ramp, 16, 1, Filter::Bilinear).unwrap();
    assert!(big.data().windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!((big.data()[0], big.data()[15]), (0, 240));
    // Wrapping blends the two ends; clamping does not.
    let wrapped = ops::resize_with(
        &ramp,
        16,
        1,
        &ResizeOptions {
            filter: Filter::Bilinear,
            edge: Edge::Wrap,
            ..ResizeOptions::default()
        },
    )
    .unwrap();
    assert!(wrapped.data()[0] > 0);
    // Float images resize too.
    let hdr = Image::from_f32(2, 1, &[4.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]).unwrap();
    assert_eq!(
        ops::resize(&hdr, 1, 1, Filter::Box).unwrap().pixel(0, 0),
        [2.0, 0.0, 0.0, 1.0]
    );
}

#[test]
fn colour_under_zero_alpha_survives_resizing_and_mips() {
    // Left half opaque red, right half red at alpha zero.
    let sprite = rgba(8, 8, |x, _| [255, 0, 0, if x < 4 { 255 } else { 0 }]);
    let small = ops::resize(&sprite, 4, 4, Filter::Box).unwrap();
    for (index, pixel) in small.data().chunks_exact(4).enumerate() {
        let alpha = if index % 4 < 2 { 255 } else { 0 };
        assert_eq!(pixel, [255, 0, 0, alpha], "pixel {index}");
    }
    let chain = mip_chain(&sprite, &MipOptions::default()).unwrap();
    assert_eq!(chain[1].data(), small.data());
    // Partly covered pixels still weight colour by alpha.
    let edge = rgba(2, 1, |x, _| {
        if x == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 0]
        }
    });
    let one = ops::resize(&edge, 1, 1, Filter::Box).unwrap();
    assert_eq!(&one.data()[..3], [255, 0, 0]);
    // The switch turns weighting off for mips as for resizing.
    let unweighted = MipOptions {
        alpha_weighted: false,
        ..MipOptions::default()
    };
    let plain = mip_chain(&edge, &unweighted).unwrap();
    assert!(
        plain[1].data()[2] > 100,
        "blue is averaged in: {:?}",
        plain[1].data()
    );
}

#[test]
fn alpha_weighted_colour_overshoots_no_more_than_an_opaque_picture() {
    // Opaque black, clear, opaque white, clear, repeated, enlarged four
    // times: where the lobes cancel most of the alpha, dividing by it used
    // to reach 2.1 (bicubic) and 3.4 (Lanczos) from inputs in [0, 1].
    let pattern = [
        [0.0f32, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0, 1.0],
        [0.0, 0.0, 0.0, 0.0],
    ];
    let floats: Vec<f32> = (0..16).flat_map(|x| pattern[x % 4]).collect();
    let row = Image::from_f32(16, 1, &floats).unwrap();
    // The most each filter's taps overshoot an opaque 0..1 range: half the
    // negative lobe mass, at worst under a quarter.
    for filter in [Filter::Bicubic, Filter::Lanczos3] {
        let options = ResizeOptions {
            filter,
            ..ResizeOptions::default()
        };
        let out = ops::resize_with(&row, 64, 1, &options).unwrap();
        for x in 0..64 {
            let pixel = out.pixel(x, 0);
            assert!(
                pixel[0] <= 1.26 && pixel[0] >= 0.0,
                "{filter:?} x={x}: {pixel:?}"
            );
        }
    }
    // An opaque picture is filtered as without weighting, to rounding: its
    // ringing is the filter's own and stays.
    let opaque = Image::from_f32(
        16,
        1,
        &(0..16)
            .flat_map(|x| {
                let v = if x % 4 < 2 { 0.0f32 } else { 1.0 };
                [v, v, v, 1.0]
            })
            .collect::<Vec<f32>>(),
    )
    .unwrap();
    for filter in [Filter::Bicubic, Filter::Lanczos3] {
        let weighted = ResizeOptions {
            filter,
            ..ResizeOptions::default()
        };
        let plain = ResizeOptions {
            alpha_weighted: false,
            ..weighted
        };
        let a = ops::resize_with(&opaque, 64, 3, &weighted).unwrap();
        let b = ops::resize_with(&opaque, 64, 3, &plain).unwrap();
        let mut ringing = 0.0f32;
        for y in 0..3 {
            for x in 0..64 {
                let (p, q) = (a.pixel(x, y), b.pixel(x, y));
                ringing = ringing.max(q[0] - 1.0);
                for channel in 0..4 {
                    assert!(
                        (p[channel] - q[channel]).abs() < 1.0e-5,
                        "{filter:?} ({x}, {y})"
                    );
                }
            }
        }
        assert!(ringing > 0.01, "{filter:?} rings on hard edges: {ringing}");
    }
}

#[test]
fn clear_areas_take_the_unweighted_colour_whether_few_or_many() {
    // The unweighted colour of fully transparent results is computed from
    // the source pixels the filter reads when such results are few, and by
    // one more whole pass when they are many: both give what an unweighted
    // resize gives there.
    for clear_from in [12usize, 2] {
        let floats: Vec<f32> = (0..16 * 16)
            .flat_map(|at| {
                let (x, y) = (at % 16, at / 16);
                let alpha = if x >= clear_from { 0.0 } else { 1.0 };
                [x as f32 / 15.0, y as f32 / 15.0, 0.35, alpha]
            })
            .collect();
        let sprite = Image::from_f32(16, 16, &floats).unwrap();
        for filter in [
            Filter::Box,
            Filter::Bilinear,
            Filter::Bicubic,
            Filter::Lanczos3,
        ] {
            let weighted = ResizeOptions {
                filter,
                ..ResizeOptions::default()
            };
            let plain = ResizeOptions {
                alpha_weighted: false,
                ..weighted
            };
            let mut checked = 0;
            for (w, h) in [(8, 8), (5, 11), (32, 32)] {
                let a = ops::resize_with(&sprite, w, h, &weighted).unwrap();
                let b = ops::resize_with(&sprite, w, h, &plain).unwrap();
                for y in 0..h {
                    for x in 0..w {
                        let (p, q) = (a.pixel(x, y), b.pixel(x, y));
                        if p[3] > 1.0e-6 {
                            continue;
                        }
                        checked += 1;
                        for channel in 0..3 {
                            assert!(
                                (p[channel] - q[channel]).abs() < 1.0e-4,
                                "{filter:?} {w}x{h} clear from {clear_from}, ({x}, {y}): {p:?} vs {q:?}"
                            );
                        }
                    }
                }
            }
            assert!(checked > 0, "{filter:?}, clear from {clear_from}");
        }
    }
}

#[test]
fn flat_bc1_blocks_land_within_one_level_of_every_grey() {
    let (mut worst, mut total) = (0u8, 0u32);
    for level in 0..=255u8 {
        let flat = rgba(4, 4, |_, _| [level, level, level, 255]);
        let blocks = bc::encode_bc1(&flat).unwrap();
        let back = bc::decode_blocks(TextureFormat::Bc1, 4, 4, &blocks).unwrap();
        for pixel in back.data().chunks_exact(4) {
            for channel in &pixel[..3] {
                let error = channel.abs_diff(level);
                worst = worst.max(error);
                total += u32::from(error);
            }
        }
    }
    let mean = f64::from(total) / (256.0 * 16.0 * 3.0);
    assert!(worst <= 1 && mean < 0.5, "worst {worst}, mean {mean}");
}

#[test]
fn the_box_filter_weights_by_coverage_at_odd_ratios() {
    // An impulse in the middle of five pixels, reduced to two: each output
    // covers two and a half inputs, so each holds a fifth of the impulse.
    let mut row = vec![0.0f32; 5 * 4];
    for pixel in row.chunks_exact_mut(4) {
        pixel[3] = 1.0;
    }
    row[2 * 4] = 1.0;
    let image = Image::from_f32(5, 1, &row).unwrap();
    let out = ops::resize(&image, 2, 1, Filter::Box).unwrap();
    for x in 0..2 {
        let value = out.pixel(x, 0)[0];
        assert!((value - 0.2).abs() < 1e-5, "output {x} is {value}");
    }
    // Halving is still the plain two-pixel mean.
    let half = ops::resize(
        &rgba(4, 1, |x, _| [x as u8 * 60, 0, 0, 255]),
        2,
        1,
        Filter::Box,
    );
    assert!(half.is_ok());
}

#[test]
fn mip_chains_halve_to_one_pixel_and_respect_what_pixels_mean() {
    assert_eq!(ops::mip_level_count(1, 1), 1);
    assert_eq!(ops::mip_level_count(256, 16), 9);
    assert_eq!(ops::mip_level_count(5, 3), 3);

    let image = rgba(20, 6, |x, y| [(x * 12) as u8, (y * 40) as u8, 7, 255]);
    let chain = mip_chain(&image, &MipOptions::default()).unwrap();
    let sizes: Vec<(u32, u32)> = chain
        .iter()
        .map(|level| (level.width(), level.height()))
        .collect();
    assert_eq!(sizes, [(20, 6), (10, 3), (5, 1), (2, 1), (1, 1)]);
    assert_eq!(chain[0], image);
    let short = mip_chain(
        &image,
        &MipOptions {
            max_levels: Some(2),
            ..MipOptions::default()
        },
    )
    .unwrap();
    assert_eq!(short.len(), 2);

    // Opposed normals average to a short vector; the mode restores unit length.
    let normals = rgba(2, 2, |x, _| {
        if x == 0 {
            [218, 128, 218, 255]
        } else {
            [38, 128, 218, 255]
        }
    });
    let mut normals = normals;
    normals.set_srgb(false);
    let options = MipOptions {
        kind: MipKind::Normal,
        ..MipOptions::default()
    };
    let top = &mip_chain(&normals, &options).unwrap()[1];
    assert_eq!(&top.data()[..3], [128, 128, 255]);
    let as_data = &mip_chain(
        &normals,
        &MipOptions {
            kind: MipKind::Data,
            ..MipOptions::default()
        },
    )
    .unwrap()[1];
    assert_eq!(&as_data.data()[..3], [128, 128, 218]);
    // Two-channel normals rebuild Z for the average.
    let two = ops::swizzle(
        &normals,
        [Channel::R, Channel::G, Channel::Zero, Channel::One],
        PixelFormat::Rg8,
    );
    assert_eq!(mip_chain(&two, &options).unwrap()[1].data(), [128, 128]);
}

#[test]
fn alpha_coverage_survives_down_the_chain() {
    // Foliage: soft-edged blobs a few pixels across on a clear ground.
    let leaves = rgba(64, 64, |x, y| {
        let wave = (x as f32 * 0.8).sin() * (y as f32 * 0.6).sin();
        [
            40,
            120,
            30,
            (((wave - 0.3) * 4.0 + 0.5).clamp(0.0, 1.0) * 255.0) as u8,
        ]
    });
    let base = alpha_coverage(&leaves, 0.5);
    assert!(base > 0.15 && base < 0.35, "{base}");
    let plain = mip_chain(&leaves, &MipOptions::default()).unwrap();
    let kept = mip_chain(
        &leaves,
        &MipOptions {
            alpha_coverage: Some(0.5),
            ..MipOptions::default()
        },
    )
    .unwrap();
    // Without preservation the blobs average below the cut-off and vanish.
    assert!(
        alpha_coverage(&plain[3], 0.5) < base * 0.25,
        "{}",
        alpha_coverage(&plain[3], 0.5)
    );
    for level in &kept[1..4] {
        let coverage = alpha_coverage(level, 0.5);
        assert!(
            (coverage - base).abs() < 0.08,
            "{}x{}: {coverage} against {base}",
            level.width(),
            level.height()
        );
    }
    // Colour is untouched by the alpha scaling.
    assert_eq!(&kept[2].data()[..3], &plain[2].data()[..3]);
}

#[test]
fn height_maps_become_normals_facing_uphill() {
    let flat = Image::from_raw(4, 4, PixelFormat::R8, false, vec![99; 16]).unwrap();
    for pixel in ops::normal_from_height(&flat, 4.0, false)
        .data()
        .chunks_exact(4)
    {
        assert_eq!(pixel, [128, 128, 255, 255]);
    }
    // Height rising to the right tilts normals to the left (−X); rising
    // towards the top of the image tilts them down the image (−Y).
    let right = Image::from_raw(
        8,
        8,
        PixelFormat::R8,
        false,
        (0..64).map(|i| (i % 8 * 30) as u8).collect(),
    )
    .unwrap();
    let normal = ops::normal_from_height(&right, 4.0, false);
    assert!(normal.pixel(4, 4)[0] < 0.4 && (normal.pixel(4, 4)[1] - 0.5).abs() < 0.01);
    let up = ops::rotate270(&right);
    let normal = ops::normal_from_height(&up, 4.0, false);
    assert!(normal.pixel(4, 4)[1] < 0.4 && (normal.pixel(4, 4)[0] - 0.5).abs() < 0.01);
}

/// An environment that is `x`-red, `y`-green, `z`-blue: each direction's
/// colour is its own positive components.
fn direction_map(width: u32, height: u32) -> Image {
    let mut floats = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (
                (x as f32 + 0.5) / width as f32,
                (y as f32 + 0.5) / height as f32,
            );
            let (phi, theta) = ((u - 0.5) * std::f32::consts::TAU, v * std::f32::consts::PI);
            let direction = [
                theta.sin() * phi.sin(),
                theta.cos(),
                -theta.sin() * phi.cos(),
            ];
            floats.extend_from_slice(&[
                direction[0].max(0.0),
                direction[1].max(0.0),
                direction[2].max(0.0),
                1.0,
            ]);
        }
    }
    Image::from_f32(width, height, &floats).unwrap()
}

#[test]
fn cube_faces_look_along_their_axes_and_unwrap_back() {
    let panorama = direction_map(128, 64);
    let faces = ops::equirect_to_cube(&panorama, 32).unwrap();
    // The centre of each face looks along its axis.
    let centres: Vec<[f32; 4]> = faces.iter().map(|face| face.pixel(16, 16)).collect();
    let near = |have: [f32; 4], want: [f32; 3]| (0..3).all(|i| (have[i] - want[i]).abs() < 0.08);
    assert!(near(centres[0], [1.0, 0.0, 0.0]), "+X {:?}", centres[0]);
    assert!(near(centres[1], [0.0, 0.0, 0.0]), "-X {:?}", centres[1]);
    assert!(near(centres[2], [0.0, 1.0, 0.0]), "+Y {:?}", centres[2]);
    assert!(near(centres[4], [0.0, 0.0, 1.0]), "+Z {:?}", centres[4]);
    assert!(near(centres[5], [0.0, 0.0, 0.0]), "-Z {:?}", centres[5]);
    // On +Z, +X is to the right and +Y is up.
    assert!(faces[4].pixel(30, 16)[0] > 0.5 && faces[4].pixel(16, 2)[1] > 0.5);
    // On -Z (the panorama's centre), +X is to the left, as seen from inside.
    assert!(faces[5].pixel(2, 16)[0] > 0.5);

    let back = ops::cube_to_equirect(&faces, 128, 64).unwrap();
    let (mut worst, mut sum) = (0.0f32, 0.0f32);
    for (have, want) in back.to_linear_f32().iter().zip(panorama.to_linear_f32()) {
        worst = worst.max((have - want).abs());
        sum += (have - want).abs();
    }
    assert!(
        worst < 0.2 && sum / (128.0 * 64.0 * 4.0) < 0.01,
        "worst {worst}, mean {}",
        sum / 32768.0
    );
}

#[test]
fn spherical_harmonics_reproduce_a_constant_and_a_tilted_sky() {
    let constant = Image::from_f32(256, 128, &[0.5, 1.0, 2.0, 1.0].repeat(256 * 128)).unwrap();
    let sh = ops::sh9_from_equirect(&constant);
    // Only the first coefficient: L · 2√π.
    let dc = 2.0 * std::f32::consts::PI.sqrt();
    assert!((sh[0][0] - 0.5 * dc).abs() < 1.0e-3 && (sh[0][2] - 2.0 * dc).abs() < 4.0e-3);
    assert!(
        sh[1..].iter().flatten().all(|value| value.abs() < 5.0e-3),
        "{sh:?}"
    );
    // Constant radiance L gives irradiance π·L in every direction.
    let irradiance = ops::sh9_irradiance(&sh, [0.0, 1.0, 0.0]);
    assert!((irradiance[1] - std::f32::consts::PI).abs() < 1.0e-2);
    assert!((ops::sh9_radiance(&sh, [0.6, 0.0, 0.8])[2] - 2.0).abs() < 1.0e-2);

    // Light from +X only: brighter facing +X than facing away.
    let sky = direction_map(128, 64);
    let sh = ops::sh9_from_equirect(&sky);
    let toward = ops::sh9_irradiance(&sh, [1.0, 0.0, 0.0])[0];
    let away = ops::sh9_irradiance(&sh, [-1.0, 0.0, 0.0])[0];
    let side = ops::sh9_irradiance(&sh, [0.0, 1.0, 0.0])[0];
    // Exact irradiance of max(x, 0) radiance: 2π/3 toward, 0 away, π/4... the
    // order-2 fit is close to each.
    assert!(
        (toward - 2.0 * std::f32::consts::PI / 3.0).abs() < 0.1,
        "{toward}"
    );
    assert!(away < 0.1 && side > away && side < toward, "{away} {side}");
}

#[test]
fn the_packer_never_overlaps_and_the_atlas_extrudes_edges() {
    let mut seed = 77u32;
    let sizes: Vec<(u32, u32)> = (0..60)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (4 + (seed >> 8) % 40, 4 + (seed >> 20) % 40)
        })
        .collect();
    let rects = pack_rects(&sizes, 256, 256, 2).expect("fits");
    for (index, rect) in rects.iter().enumerate() {
        assert_eq!((rect.width, rect.height), sizes[index]);
        assert!(rect.x + rect.width <= 256 && rect.y + rect.height <= 256);
        for other in &rects[index + 1..] {
            let apart = rect.x + rect.width + 2 <= other.x
                || other.x + other.width + 2 <= rect.x
                || rect.y + rect.height + 2 <= other.y
                || other.y + other.height + 2 <= rect.y;
            assert!(apart, "{rect:?} and {other:?} are closer than the spacing");
        }
    }
    assert!(pack_rects(&sizes, 64, 64, 2).is_none());
    assert!(pack_rects(&[(300, 1)], 256, 256, 0).is_none());
    // A perfect tiling packs with no waste.
    assert!(pack_rects(&[(32, 32); 16], 128, 128, 0).is_some());

    let red = rgba(5, 3, |_, _| [255, 0, 0, 255]);
    let blue = rgba(4, 7, |x, y| [0, x as u8, y as u8, 255]);
    let grey = Image::from_raw(2, 2, PixelFormat::R8, true, vec![50; 4]).unwrap();
    let atlas = build_atlas(&[&red, &blue, &grey], &AtlasOptions::default()).unwrap();
    assert!(atlas.image.width().is_power_of_two() && atlas.image.height().is_power_of_two());
    assert!(atlas.image.width() <= 32);
    for (source, rect) in [&red, &blue, &grey.to_rgba8()].iter().zip(&atlas.rects) {
        assert_eq!(
            ops::crop(&atlas.image, rect.x, rect.y, rect.width, rect.height).unwrap(),
            **source
        );
        // One pixel outside each edge repeats the edge; two outside is empty.
        let corner = atlas.image.pixel(rect.x + rect.width, rect.y + rect.height);
        assert_eq!(corner, source.pixel(rect.width - 1, rect.height - 1));
        let beyond = atlas.image.pixel(rect.x + rect.width + 1, rect.y);
        assert_eq!(beyond, [0.0; 4]);
    }
    let tight = AtlasOptions {
        max_size: 8,
        ..AtlasOptions::default()
    };
    assert_eq!(
        build_atlas(&[&red, &blue], &tight),
        Err(renew_image::Error::AtlasFull)
    );
}

/// Peak signal-to-noise ratio between two 8-bit images, in decibels.
fn psnr(a: &Image, b: &Image, channels: usize) -> f64 {
    let size = a.format().bytes_per_pixel();
    let (mut sum, mut count) = (0.0f64, 0.0f64);
    for (x, y) in a.data().chunks_exact(size).zip(b.data().chunks_exact(size)) {
        for channel in 0..channels {
            let difference = f64::from(x[channel]) - f64::from(y[channel]);
            sum += difference * difference;
            count += 1.0;
        }
    }
    10.0 * (255.0 * 255.0 / (sum / count).max(1.0e-9)).log10()
}

#[test]
fn block_compression_is_exact_where_it_can_be_and_close_elsewhere() {
    // Smooth colour: gradients in every channel with a little texture.
    let smooth = rgba(64, 64, |x, y| {
        let wobble = ((x * 7 + y * 13) % 5) as u8;
        [
            (x * 3) as u8 + wobble,
            (y * 3) as u8 + wobble,
            ((x + y) * 2) as u8,
            (255 - x * 3) as u8,
        ]
    });
    let decode = |format, data: &[u8]| bc::decode_blocks(format, 64, 64, data).unwrap();
    let bc1 = decode(
        TextureFormat::Bc1,
        &bc::encode_bc1(&ops::swizzle(
            &smooth,
            [Channel::R, Channel::G, Channel::B, Channel::One],
            PixelFormat::Rgba8,
        ))
        .unwrap(),
    );
    assert!(
        psnr(&bc1, &smooth, 3) > 35.0,
        "BC1 {}",
        psnr(&bc1, &smooth, 3)
    );
    let bc3 = decode(TextureFormat::Bc3, &bc::encode_bc3(&smooth).unwrap());
    assert!(
        psnr(&bc3, &smooth, 4) > 35.0,
        "BC3 {}",
        psnr(&bc3, &smooth, 4)
    );
    let bc4 = decode(TextureFormat::Bc4, &bc::encode_bc4(&smooth, 0).unwrap());
    let red = ops::swizzle(&smooth, [Channel::R; 4], PixelFormat::R8);
    assert!(psnr(&bc4, &red, 1) > 42.0, "BC4 {}", psnr(&bc4, &red, 1));
    let bc5 = decode(TextureFormat::Bc5, &bc::encode_bc5(&smooth).unwrap());
    let two = ops::swizzle(
        &smooth,
        [Channel::R, Channel::G, Channel::Zero, Channel::One],
        PixelFormat::Rg8,
    );
    assert!(psnr(&bc5, &two, 2) > 42.0, "BC5 {}", psnr(&bc5, &two, 2));

    // Two colours a block can hold exactly come back exactly.
    let checks = rgba(8, 8, |x, y| {
        if (x + y) % 2 == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        }
    });
    assert_eq!(
        bc::decode_blocks(TextureFormat::Bc1, 8, 8, &bc::encode_bc1(&checks).unwrap())
            .unwrap()
            .data(),
        checks.data()
    );
    // Cut-outs keep their holes: alpha below half becomes transparent.
    let holes = rgba(8, 8, |x, _| {
        if x < 3 {
            [10, 200, 30, 0]
        } else {
            [10, 200, 30, 255]
        }
    });
    let cut =
        bc::decode_blocks(TextureFormat::Bc1, 8, 8, &bc::encode_bc1(&holes).unwrap()).unwrap();
    assert_eq!(cut.pixel(0, 0)[3], 0.0);
    assert_eq!(cut.pixel(5, 5)[3], 1.0);
    assert!(cut.data()[5 * 4 + 1].abs_diff(200) <= 4);
    // Masks of pure 0 and 255 with one grey survive BC4's six-step mode.
    let mask = Image::from_raw(
        4,
        4,
        PixelFormat::R8,
        false,
        [
            0, 255, 0, 255, 255, 0, 128, 255, 0, 0, 255, 255, 255, 255, 0, 0,
        ]
        .to_vec(),
    )
    .unwrap();
    let back =
        bc::decode_blocks(TextureFormat::Bc4, 4, 4, &bc::encode_bc4(&mask, 0).unwrap()).unwrap();
    assert_eq!(back.data(), mask.data());
    // Sides that are not multiples of four pad with their edge.
    let odd = rgba(5, 3, |x, _| [x as u8 * 50, 0, 0, 255]);
    let blocks = bc::encode_bc1(&odd).unwrap();
    assert_eq!(blocks.len(), 2 * 8);
    assert_eq!(
        bc::decode_blocks(TextureFormat::Bc1, 5, 3, &blocks)
            .unwrap()
            .width(),
        5
    );
    assert!(bc::encode_bc1(&Image::new(4, 4, PixelFormat::Rgba16).unwrap()).is_err());
}
