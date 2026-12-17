//! Encode → decode round trips for every codec, hand-built files for the
//! variants the encoders never write, and the promise that no byte string
//! panics a decoder.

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

use renew_image::texture::{self, Texture, TextureFormat};
use renew_image::{
    Error, FileFormat, Image, PixelFormat, decode, decode_with, encode_bmp, encode_hdr, encode_png,
    encode_qoi, encode_tga, sniff,
};

/// A picture with gradients, noise, flat runs and varied alpha.
fn picture(width: u32, height: u32, format: PixelFormat, opaque: bool) -> Image {
    let mut seed = 0x1357_9bdfu32;
    let size = format.bytes_per_pixel();
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            for channel in 0..size {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let value = match (x / 5 + y / 3) % 3 {
                    0 => (x * 7 + y * 3 + channel as u32 * 40) as u8,
                    1 => (seed >> 24) as u8,
                    _ => 90,
                };
                data.push(value);
            }
        }
    }
    if opaque && format == PixelFormat::Rgba8 {
        for pixel in data.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    if format == PixelFormat::Rgba32F {
        // Bytes are not meaningful floats; fill with a smooth HDR ramp.
        let floats: Vec<f32> = (0..width * height * 4)
            .map(|at| {
                if at % 4 == 3 {
                    1.0
                } else {
                    (at % 97) as f32 * 0.37
                }
            })
            .collect();
        return Image::from_f32(width, height, &floats).unwrap();
    }
    Image::from_raw(width, height, format, true, data).unwrap()
}

/// A BMP with a 40-byte header.
fn bmp(
    width: i32,
    height: i32,
    bits: u16,
    compression: u32,
    palette: &[u8],
    masks: &[u32],
    pixels: &[u8],
) -> Vec<u8> {
    let offset = 14 + 40 + masks.len() * 4 + palette.len();
    let mut file = b"BM".to_vec();
    file.extend_from_slice(&((offset + pixels.len()) as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&(offset as u32).to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&width.to_le_bytes());
    file.extend_from_slice(&height.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&bits.to_le_bytes());
    file.extend_from_slice(&compression.to_le_bytes());
    file.extend_from_slice(&[0; 12]);
    file.extend_from_slice(&((palette.len() / 4) as u32).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    for mask in masks {
        file.extend_from_slice(&mask.to_le_bytes());
    }
    file.extend_from_slice(palette);
    file.extend_from_slice(pixels);
    file
}

/// A DDS with the 124-byte header only.
fn dds(
    width: u32,
    height: u32,
    pf_flags: u32,
    four_cc: [u8; 4],
    bits: u32,
    masks: [u32; 4],
    data: &[u8],
) -> Vec<u8> {
    let mut words = [0u32; 31];
    words[0] = 124;
    words[1] = 0x1007;
    words[2] = height;
    words[3] = width;
    words[18] = 32;
    words[19] = pf_flags;
    words[20] = u32::from_le_bytes(four_cc);
    words[21] = bits;
    words[22..26].copy_from_slice(&masks);
    words[26] = 0x1000;
    let mut file = b"DDS ".to_vec();
    for word in words {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend_from_slice(data);
    file
}

#[test]
fn png_round_trips_every_integer_format() {
    for format in [
        PixelFormat::R8,
        PixelFormat::Rg8,
        PixelFormat::Rgba8,
        PixelFormat::R16,
        PixelFormat::Rgba16,
    ] {
        for opaque in [false, true] {
            let mut image = picture(37, 21, format, opaque);
            if opaque && format == PixelFormat::Rgba16 {
                for pixel in image.data_mut().chunks_exact_mut(8) {
                    pixel[6] = 255;
                    pixel[7] = 255;
                }
            }
            let file = encode_png(&image).unwrap();
            assert_eq!(sniff(&file), Some(FileFormat::Png));
            assert_eq!(decode(&file).unwrap(), image, "{format:?} opaque={opaque}");
        }
    }
    // The linear flag survives through the gamma chunk.
    let mut linear = picture(8, 8, PixelFormat::Rgba8, false);
    linear.set_srgb(false);
    assert!(!decode(&encode_png(&linear).unwrap()).unwrap().is_srgb());
    assert!(matches!(
        encode_png(&picture(4, 4, PixelFormat::Rgba32F, false)),
        Err(Error::PixelFormat { .. })
    ));
}

#[test]
fn tga_round_trips_raw_and_run_length() {
    for format in [PixelFormat::R8, PixelFormat::Rg8, PixelFormat::Rgba8] {
        for opaque in [false, true] {
            for rle in [false, true] {
                let image = picture(33, 17, format, opaque);
                let file = encode_tga(&image, rle).unwrap();
                assert_eq!(sniff(&file), Some(FileFormat::Tga));
                assert_eq!(decode(&file).unwrap(), image, "{format:?} rle={rle}");
            }
        }
    }
    // Run-length encoding pays on flat pictures.
    let flat = Image::from_raw(64, 64, PixelFormat::Rgba8, true, vec![200; 64 * 64 * 4]).unwrap();
    assert!(encode_tga(&flat, true).unwrap().len() < encode_tga(&flat, false).unwrap().len() / 20);
}

#[test]
fn tga_reads_colour_maps_sixteen_bit_and_bottom_up_files() {
    // A 2x2 colour-mapped file, bottom-up, with a 24-bit map of 3 entries.
    let mut file = vec![0, 1, 1, 0, 0, 3, 0, 24, 0, 0, 0, 0, 2, 0, 2, 0, 8, 0];
    file.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0]); // red, green, blue as BGR
    file.extend_from_slice(&[0, 1, 2, 0]); // bottom row first
    let image = decode(&file).unwrap();
    assert_eq!(image.format(), PixelFormat::Rgba8);
    assert_eq!(
        image.data(),
        [
            0, 0, 255, 255, 255, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255
        ],
        "the file's second row is the picture's first"
    );
    // An index past the map is refused by name.
    let mut bad = file.clone();
    *bad.last_mut().unwrap() = 9;
    assert!(matches!(
        decode(&bad),
        Err(Error::Malformed {
            format: FileFormat::Tga,
            ..
        })
    ));

    // 16-bit truecolour, top-down, run-length: three pure-red pixels.
    let mut file = vec![0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 1, 0, 16, 0x20];
    file.extend_from_slice(&[0x82, 0x00, 0x7C]);
    assert_eq!(decode(&file).unwrap().data(), [255, 0, 0, 255].repeat(3));
}

#[test]
fn bmp_round_trips_and_reads_palettes_bitfields_and_rle() {
    for (format, opaque) in [
        (PixelFormat::R8, false),
        (PixelFormat::Rgba8, true),
        (PixelFormat::Rgba8, false),
    ] {
        let image = picture(19, 11, format, opaque);
        let file = encode_bmp(&image).unwrap();
        assert_eq!(sniff(&file), Some(FileFormat::Bmp));
        let back = decode(&file).unwrap();
        let want = renew_image::ops::convert(&image, PixelFormat::Rgba8, true);
        assert_eq!(back, want, "{format:?} opaque={opaque}");
    }

    let palette = [0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0]; // red, green, blue as BGRX
    let (red, green, blue) = ([255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]);

    // 1-bit, bottom-up: rows "10" then "01" in the file.
    let file = bmp(
        2,
        2,
        1,
        0,
        &palette[..8],
        &[],
        &[0x80, 0, 0, 0, 0x40, 0, 0, 0],
    );
    assert_eq!(
        decode(&file).unwrap().data(),
        [red, green, green, red].concat()
    );
    // 4-bit, top-down (negative height).
    let file = bmp(3, -1, 4, 0, &palette, &[], &[0x01, 0x20, 0, 0]);
    assert_eq!(decode(&file).unwrap().data(), [red, green, blue].concat());
    // 8-bit RLE: a run of three reds, end of line, two literal pixels, end.
    let rle = [3, 0, 0, 0, 0, 3, 1, 2, 1, 0, 0, 1];
    let file = bmp(3, 2, 8, 1, &palette, &[], &rle);
    assert_eq!(
        decode(&file).unwrap().data(),
        [green, blue, green, red, red, red].concat(),
        "the stream's first line is the bottom row"
    );
    // 16-bit 5:6:5 through bit masks.
    let file = bmp(
        2,
        1,
        16,
        3,
        &[],
        &[0xF800, 0x07E0, 0x001F],
        &[0x00, 0xF8, 0xE0, 0x07],
    );
    assert_eq!(decode(&file).unwrap().data(), [red, green].concat());
    // 32-bit without masks: alpha is used only if any pixel has some.
    let file = bmp(2, 1, 32, 0, &[], &[], &[0, 0, 255, 0, 0, 255, 0, 0]);
    assert_eq!(decode(&file).unwrap().data(), [red, green].concat());
    let file = bmp(2, 1, 32, 0, &[], &[], &[0, 0, 255, 128, 0, 255, 0, 0]);
    assert_eq!(
        decode(&file).unwrap().data(),
        [255, 0, 0, 128, 0, 255, 0, 0]
    );
    // Embedded JPEG is named, not guessed at.
    let file = bmp(2, 1, 24, 4, &[], &[], &[0; 8]);
    assert!(matches!(
        decode(&file),
        Err(Error::Unsupported {
            format: FileFormat::Bmp,
            ..
        })
    ));
}

#[test]
fn qoi_round_trips_and_matches_the_format_byte_for_byte() {
    for opaque in [false, true] {
        let image = picture(40, 23, PixelFormat::Rgba8, opaque);
        let file = encode_qoi(&image).unwrap();
        assert_eq!(sniff(&file), Some(FileFormat::Qoi));
        assert_eq!(decode(&file).unwrap(), image);
    }
    // Two pixels of one colour: an RGB chunk, then a run of one.
    let image = Image::from_raw(
        2,
        1,
        PixelFormat::Rgba8,
        true,
        [200, 100, 50, 255].repeat(2),
    )
    .unwrap();
    let file = encode_qoi(&image).unwrap();
    assert_eq!(
        &file[..14],
        [b'q', b'o', b'i', b'f', 0, 0, 0, 2, 0, 0, 0, 1, 3, 0]
    );
    assert_eq!(
        &file[14..],
        [0xFE, 200, 100, 50, 0xC0, 0, 0, 0, 0, 0, 0, 0, 1]
    );
}

#[test]
fn hdr_round_trips_within_its_precision_and_reads_flat_files() {
    for width in [5u32, 64] {
        let image = picture(width, 9, PixelFormat::Rgba32F, false);
        let file = encode_hdr(&image).unwrap();
        assert_eq!(sniff(&file), Some(FileFormat::Hdr));
        let back = decode(&file).unwrap();
        assert_eq!(back.format(), PixelFormat::Rgba32F);
        assert_eq!((back.width(), back.height()), (width, 9));
        for (have, want) in back
            .to_linear_f32()
            .chunks_exact(4)
            .zip(image.to_linear_f32().chunks_exact(4))
        {
            let brightest = want[0].max(want[1]).max(want[2]);
            for channel in 0..3 {
                assert!((have[channel] - want[channel]).abs() <= brightest / 200.0 + 1.0e-6);
            }
            assert_eq!(have[3], 1.0);
        }
    }
    // A flat (uncompressed) file stored bottom-up: one column, two rows.
    let mut file = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n+Y 2 +X 1\n".to_vec();
    file.extend_from_slice(&[128, 0, 0, 129, 0, 128, 0, 130]);
    let image = decode(&file).unwrap();
    assert_eq!(
        image.pixel(0, 0),
        [0.0, 2.0, 0.0, 1.0],
        "the file's last row is the top"
    );
    assert_eq!(image.pixel(0, 1), [1.0, 0.0, 0.0, 1.0]);
    let xyz = b"#?RADIANCE\nFORMAT=32-bit_rle_xyze\n\n-Y 1 +X 1\n\0\0\0\0".to_vec();
    assert!(matches!(
        decode(&xyz),
        Err(Error::Unsupported {
            format: FileFormat::Hdr,
            ..
        })
    ));
}

#[test]
fn exr_round_trips_floats_exactly_and_reads_half_channels() {
    // Values a float image may hold and an 8-bit one may not.
    let floats: Vec<f32> = (0..40 * 21 * 4)
        .map(|at| match at % 4 {
            0 => at as f32 * 0.37 - 50.0,
            1 => 1.0e-6 * at as f32,
            2 => 65_000.5,
            _ => (at % 11) as f32 / 10.0,
        })
        .collect();
    let image = Image::from_f32(40, 21, &floats).unwrap();
    let file = renew_image::encode_exr(&image).unwrap();
    assert_eq!(sniff(&file), Some(FileFormat::Exr));
    assert!(file.len() < floats.len() * 4, "the ZIP blocks compress");
    assert_eq!(decode(&file).unwrap(), image);
    // An 8-bit picture is stored as linear light.
    let grey = Image::from_raw(1, 1, PixelFormat::Rgba8, true, vec![128, 128, 128, 255]).unwrap();
    let back = decode(&renew_image::encode_exr(&grey).unwrap()).unwrap();
    assert!((back.pixel(0, 0)[0] - 0.2158).abs() < 0.001);

    // A hand-built uncompressed file: 2x1, half-float channels B, G, R.
    let mut file = vec![0x76, 0x2F, 0x31, 0x01, 2, 0, 0, 0];
    let mut attribute = |name: &str, kind: &str, value: &[u8]| {
        file.extend_from_slice(name.as_bytes());
        file.push(0);
        file.extend_from_slice(kind.as_bytes());
        file.push(0);
        file.extend_from_slice(&(value.len() as u32).to_le_bytes());
        file.extend_from_slice(value);
    };
    let mut channels = Vec::new();
    for name in *b"BGR" {
        channels.extend_from_slice(&[name, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    }
    channels.push(0);
    attribute("channels", "chlist", &channels);
    attribute("compression", "compression", &[0]);
    attribute(
        "dataWindow",
        "box2i",
        &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    );
    file.push(0);
    let chunk_at = file.len() as u64 + 8;
    file.extend_from_slice(&chunk_at.to_le_bytes());
    file.extend_from_slice(&[0, 0, 0, 0, 12, 0, 0, 0]);
    // B = (0.5, 2.0), G = (1.0, 0.0), R = (-2.0, 0.25) as half floats.
    for half in [0x3800u16, 0x4000, 0x3C00, 0x0000, 0xC000, 0x3400] {
        file.extend_from_slice(&half.to_le_bytes());
    }
    let image = decode(&file).unwrap();
    assert_eq!(image.pixel(0, 0), [-2.0, 1.0, 0.5, 1.0]);
    assert_eq!(image.pixel(1, 0), [0.25, 0.0, 2.0, 1.0]);
    // Wavelet compression is named, not attempted.
    let at = file
        .windows(11)
        .position(|window| window == b"compression")
        .unwrap();
    file[at + 28] = 4;
    assert!(matches!(
        decode(&file),
        Err(Error::Unsupported {
            format: FileFormat::Exr,
            ..
        })
    ));
}

#[test]
fn dds_round_trips_pixels_mips_and_blocks() {
    for format in [
        PixelFormat::R8,
        PixelFormat::Rg8,
        PixelFormat::Rgba8,
        PixelFormat::R16,
        PixelFormat::Rgba16,
        PixelFormat::Rgba32F,
    ] {
        let image = picture(16, 8, format, false);
        let mips =
            renew_image::ops::mip_chain(&image, &renew_image::ops::MipOptions::default()).unwrap();
        let texture = Texture::from_mips(&mips).unwrap();
        let file = texture::encode_dds(&texture).unwrap();
        assert_eq!(sniff(&file), Some(FileFormat::Dds));
        let back = texture::decode_texture(&file).unwrap();
        assert_eq!(back.mip_levels, 5);
        assert_eq!(back.surface(0, 4).unwrap().width, 1);
        // DDS has no sRGB variant for one- and two-channel and 16-bit data.
        let keeps_flag = format == PixelFormat::Rgba8;
        assert_eq!(back.srgb, texture.srgb && keeps_flag, "{format:?}");
        assert_eq!(back.surfaces, texture.surfaces, "{format:?}");
        assert_eq!(decode(&file).unwrap().data(), image.data());
    }
    // Six faces with a mip chain each make a cube map that reads back whole.
    let faces: Vec<Vec<Image>> = (0..6)
        .map(|face| {
            let mut image = picture(8, 8, PixelFormat::Rgba8, true);
            image.data_mut()[0] = face;
            renew_image::ops::mip_chain(&image, &renew_image::ops::MipOptions::default()).unwrap()
        })
        .collect();
    let chains: Vec<&[Image]> = faces.iter().map(Vec::as_slice).collect();
    let cube = Texture::from_layers(&chains, true).unwrap();
    assert_eq!((cube.layers, cube.mip_levels, cube.cube), (6, 4, true));
    let back = texture::decode_texture(&texture::encode_dds(&cube).unwrap()).unwrap();
    assert_eq!(back, cube);
    assert_eq!(back.level_image(3, 0).unwrap().data()[0], 3);
    assert!(Texture::from_layers(&chains[..5], true).is_err());

    let image = picture(18, 10, PixelFormat::Rgba8, false);
    for format in [
        TextureFormat::Bc1,
        TextureFormat::Bc3,
        TextureFormat::Bc4,
        TextureFormat::Bc5,
    ] {
        let texture =
            renew_image::bc::compress_chain(std::slice::from_ref(&image), format).unwrap();
        let file = texture::encode_dds(&texture).unwrap();
        let back = texture::decode_texture(&file).unwrap();
        assert_eq!(back, texture, "{format:?}");
        let pixels = decode(&file).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (18, 10));
    }
}

#[test]
fn legacy_dds_headers_with_masks_and_fourcc_decode() {
    // B8G8R8A8 through masks.
    let file = dds(
        2,
        1,
        0x41,
        [0; 4],
        32,
        [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000],
        &[1, 2, 3, 4, 5, 6, 7, 8],
    );
    assert_eq!(decode(&file).unwrap().data(), [3, 2, 1, 4, 7, 6, 5, 8]);
    // R5G6B5: pure red then pure blue.
    let file = dds(
        2,
        1,
        0x40,
        [0; 4],
        16,
        [0xF800, 0x07E0, 0x001F, 0],
        &[0x00, 0xF8, 0x1F, 0x00],
    );
    assert_eq!(
        decode(&file).unwrap().data(),
        [255, 0, 0, 255, 0, 0, 255, 255]
    );
    // 8-bit luminance.
    let file = dds(2, 1, 0x2_0000, [0; 4], 8, [0xFF, 0, 0, 0], &[9, 200]);
    let image = decode(&file).unwrap();
    assert_eq!(
        (image.format(), image.data()),
        (PixelFormat::R8, &[9u8, 200][..])
    );
    // DXT1: one block, both endpoints white, so every pixel is white.
    let file = dds(
        4,
        4,
        0x4,
        *b"DXT1",
        0,
        [0; 4],
        &[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0],
    );
    let texture = texture::decode_texture(&file).unwrap();
    assert_eq!(texture.format, TextureFormat::Bc1);
    assert_eq!(decode(&file).unwrap().data(), [255u8; 64]);
    // BC7 is carried but not decoded, and says so.
    let mut bc7 = dds(4, 4, 0x4, *b"DX10", 0, [0; 4], &[]);
    for word in [98u32, 3, 0, 1, 0] {
        bc7.extend_from_slice(&word.to_le_bytes());
    }
    bc7.extend_from_slice(&[0x55; 16]);
    assert_eq!(
        texture::decode_texture(&bc7).unwrap().surfaces[0].data,
        [0x55; 16]
    );
    assert!(matches!(decode(&bc7), Err(Error::Unsupported { .. })));
}

#[test]
fn ktx2_files_decode_with_their_levels() {
    // RGBA8 sRGB, 2x2 with two levels, level data after the index.
    let mut file = vec![
        0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ];
    for word in [43u32, 1, 2, 2, 0, 0, 1, 2, 0] {
        file.extend_from_slice(&word.to_le_bytes());
    }
    file.extend_from_slice(&[0; 32]); // the DFD / key-value / supercompression index
    let base: Vec<u8> = (0..16).collect();
    let small = [9u8, 8, 7, 6];
    let first_offset = 80 + 2 * 24;
    for (offset, length) in [(first_offset + 4, 16u64), (first_offset, 4)] {
        file.extend_from_slice(&(offset as u64).to_le_bytes());
        file.extend_from_slice(&length.to_le_bytes());
        file.extend_from_slice(&length.to_le_bytes());
    }
    file.extend_from_slice(&small);
    file.extend_from_slice(&base);
    assert_eq!(sniff(&file), Some(FileFormat::Ktx2));
    let texture = texture::decode_texture(&file).unwrap();
    assert_eq!(
        (
            texture.width,
            texture.height,
            texture.mip_levels,
            texture.layers
        ),
        (2, 2, 2, 1)
    );
    assert!(texture.srgb);
    assert_eq!(texture.surface(0, 0).unwrap().data, base);
    assert_eq!(texture.surface(0, 1).unwrap().data, small);
    assert_eq!(decode(&file).unwrap().data(), base);
    // Supercompression is refused by name.
    let mut packed = file.clone();
    packed[44] = 2;
    assert!(matches!(
        decode(&packed),
        Err(Error::Unsupported {
            format: FileFormat::Ktx2,
            ..
        })
    ));
}

#[test]
fn luminance_dds_with_masks_outside_the_pixel_read_the_conventional_layout() {
    // As one widely used writer emits them: 8-bit luminance with every mask
    // at FF000000, and luminance + alpha whose alpha mask is FF000000.
    let grey = dds(
        3,
        1,
        0x0002_0000,
        [0; 4],
        8,
        [0xFF00_0000, 0xFF00_0000, 0xFF00_0000, 0],
        &[10, 128, 250],
    );
    let image = decode(&grey).unwrap();
    assert_eq!(image.format(), PixelFormat::R8);
    assert_eq!(image.data(), [10, 128, 250]);
    let grey_alpha = dds(
        2,
        1,
        0x0002_0001,
        [0; 4],
        16,
        [0xFF, 0xFF, 0xFF, 0xFF00_0000],
        &[40, 200, 90, 7],
    );
    let image = decode(&grey_alpha).unwrap();
    assert_eq!(image.format(), PixelFormat::Rg8);
    assert_eq!(image.data(), [40, 200, 90, 7]);
}

#[test]
fn no_truncation_or_corruption_panics_and_limits_are_enforced() {
    let rgba = picture(24, 13, PixelFormat::Rgba8, false);
    let grey = picture(24, 13, PixelFormat::R8, false);
    let float = picture(24, 13, PixelFormat::Rgba32F, false);
    let texture = Texture::from_mips(
        &renew_image::ops::mip_chain(&rgba, &renew_image::ops::MipOptions::default()).unwrap(),
    )
    .unwrap();
    let files = [
        encode_png(&rgba).unwrap(),
        encode_tga(&rgba, true).unwrap(),
        encode_tga(&grey, false).unwrap(),
        encode_bmp(&rgba).unwrap(),
        encode_bmp(&grey).unwrap(),
        encode_qoi(&rgba).unwrap(),
        encode_hdr(&float).unwrap(),
        texture::encode_dds(&texture).unwrap(),
        renew_image::encode_exr(&float).unwrap(),
    ];
    let mut seed = 0x0bad_5eedu32;
    for file in &files {
        let format = sniff(file).unwrap();
        // Every prefix: an error or (TGA and BMP carry trailing bytes that
        // are not pixels) the whole picture, never a panic.
        for keep in 0..file.len() {
            if let Ok(image) = decode(&file[..keep]) {
                assert!(
                    matches!(format, FileFormat::Tga | FileFormat::Bmp | FileFormat::Qoi),
                    "{format:?} decoded from {keep} of {} bytes",
                    file.len()
                );
                assert_eq!((image.width(), image.height()), (24, 13));
            }
        }
        for _ in 0..300 {
            let mut copy = file.clone();
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (seed >> 8) as usize % copy.len();
                copy[at] = (seed >> 24) as u8;
            }
            let _ = decode(&copy);
            let _ = texture::decode_texture(&copy);
        }
        // A limit below the picture refuses it before decoding.
        let options = renew_image::DecodeOptions {
            limits: renew_image::Limits {
                max_width: 16,
                ..renew_image::Limits::default()
            },
            apply_orientation: false,
        };
        assert!(
            matches!(decode_with(file, &options), Err(Error::TooLarge { .. })),
            "{format:?}"
        );
    }
    assert_eq!(decode(b"neither fish nor fowl"), Err(Error::UnknownFormat));
    assert_eq!(decode(&[]), Err(Error::UnknownFormat));
}
