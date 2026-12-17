//! Files other tools wrote, read at test time and never committed.
//!
//! Source: the directory named by `RENEW_TEST_IMAGE_DIR`, and only that.
//! Without it every test here passes without doing anything; the committed
//! fixtures of `renew-jpeg` and the other test files cover the decoders on
//! every machine.
//!
//! Pictures for a person to look at are written under `CARGO_TARGET_DIR`
//! when that is set, never into the repository.

// The library never touches the filesystem; these tests exist to. Helpers
// outside a `#[test]` function are not covered by the test allowances.
#![allow(clippy::disallowed_methods, clippy::print_stdout)]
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

use std::path::{Path, PathBuf};

use renew_image::ops::{self, Filter};
use renew_image::{FileFormat, Image, PixelFormat, decode, decode_with, encode_png, sniff};

const EXTENSIONS: [&str; 12] = [
    "jpg", "jpeg", "png", "tga", "bmp", "hdr", "exr", "qoi", "dds", "ktx2", "webp", "glb",
];

/// Every candidate file under `root`, smallest first.
fn files_under(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    EXTENSIONS
                        .iter()
                        .any(|known| ext.eq_ignore_ascii_case(known))
                })
            {
                let size = entry.metadata().map_or(u64::MAX, |meta| meta.len());
                found.push((size, path));
            }
        }
    }
    found.sort();
    found
        .into_iter()
        .take(limit)
        .map(|(_, path)| path)
        .collect()
}

/// The four smallest image files under
/// `RENEW_TEST_IMAGE_DIR`: enough to cover a few real encoders without
/// making an unoptimised test run crawl. Empty when the variable is unset.
fn wallpapers() -> Vec<PathBuf> {
    std::env::var("RENEW_TEST_IMAGE_DIR")
        .map(|root| files_under(Path::new(&root), 4))
        .unwrap_or_default()
}

fn output_directory() -> Option<PathBuf> {
    let directory = PathBuf::from(std::env::var("CARGO_TARGET_DIR").ok()?).join("image-checks");
    std::fs::create_dir_all(&directory).ok()?;
    Some(directory)
}

fn mean(image: &Image) -> [f64; 4] {
    let rgba = image.to_rgba8();
    let mut sum = [0.0f64; 4];
    for pixel in rgba.data().chunks_exact(4) {
        for (total, value) in sum.iter_mut().zip(pixel) {
            *total += f64::from(*value);
        }
    }
    sum.map(|total| total / (f64::from(image.width()) * f64::from(image.height())))
}

#[test]
fn stock_jpegs_decode_and_survive_the_pipeline() {
    let out = output_directory();
    for path in wallpapers() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if sniff(&bytes) != Some(FileFormat::Jpeg) {
            continue;
        }
        let info =
            renew_jpeg::read_info(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let decoded = decode_with(&bytes, &renew_image::DecodeOptions::default())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let image = &decoded.image;
        assert_eq!((image.width(), image.height()), (info.width, info.height));
        assert!(!decoded.truncated && !decoded.damaged, "{}", path.display());
        assert!(image.is_srgb());
        assert_eq!(
            image.format(),
            if info.components == 1 {
                PixelFormat::R8
            } else {
                PixelFormat::Rgba8
            }
        );

        // A second path to the same statistic: the mean of the picture is
        // the mean of its box-filtered reduction, whatever the decoder did.
        let small_width = (image.width() / 8).max(1);
        let small_height = (image.height() / 8).max(1);
        let options = ops::ResizeOptions {
            filter: Filter::Box,
            linear_light: false,
            ..ops::ResizeOptions::default()
        };
        let small = ops::resize_with(image, small_width, small_height, &options).unwrap();
        for (whole, reduced) in mean(image).iter().zip(mean(&small)) {
            assert!(
                (whole - reduced).abs() < 1.5,
                "{}: {whole} against {reduced}",
                path.display()
            );
        }

        // Half the file still gives a picture of the right size, and says so.
        let half = decode_with(
            &bytes[..bytes.len() / 2],
            &renew_image::DecodeOptions::default(),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(half.truncated);
        assert_eq!(
            (half.image.width(), half.image.height()),
            (info.width, info.height)
        );

        let Some(out) = &out else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("picture");
        // A reduction of the whole picture, a full-resolution detail, and
        // the truncated decode, for a person to look at.
        let filter = if image.width() <= 1024 {
            Filter::Lanczos3
        } else {
            Filter::Box
        };
        let preview = ops::resize(
            image,
            640,
            (640 * image.height() / image.width()).max(1),
            filter,
        )
        .unwrap();
        let png = encode_png(&preview).unwrap();
        assert_eq!(
            decode(&png).unwrap(),
            preview,
            "the PNG round trip of a photograph"
        );
        std::fs::write(out.join(format!("{stem}-preview.png")), &png).unwrap();
        let side = 256.min(image.width()).min(image.height());
        let detail = ops::crop(
            image,
            (image.width() - side) / 2,
            (image.height() - side) / 2,
            side,
            side,
        )
        .unwrap();
        std::fs::write(
            out.join(format!("{stem}-detail.png")),
            encode_png(&detail).unwrap(),
        )
        .unwrap();
        let cut = ops::resize(
            &half.image,
            320,
            (320 * image.height() / image.width()).max(1),
            Filter::Box,
        )
        .unwrap();
        std::fs::write(
            out.join(format!("{stem}-truncated.png")),
            encode_png(&cut).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn a_photograph_through_mips_cube_faces_and_an_atlas() {
    let Some(out) = output_directory() else {
        return;
    };
    let Some(image) = wallpapers()
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .find_map(|bytes| {
            decode(&bytes)
                .ok()
                .filter(|image| image.format() == PixelFormat::Rgba8)
        })
    else {
        return;
    };
    let base = ops::resize(&image, 256, 128, Filter::Lanczos3).unwrap();
    let chain = ops::mip_chain(&base, &ops::MipOptions::default()).unwrap();
    assert_eq!(chain.len(), 9);
    let faces = ops::equirect_to_cube(&base, 64).unwrap();
    let mut entries: Vec<&Image> = chain.iter().collect();
    entries.extend(faces.iter());
    let atlas =
        renew_image::atlas::build_atlas(&entries, &renew_image::atlas::AtlasOptions::default())
            .unwrap();
    assert_eq!(atlas.rects.len(), entries.len());
    std::fs::write(
        out.join("pipeline-atlas.png"),
        encode_png(&atlas.image).unwrap(),
    )
    .unwrap();

    // Block compression of a real picture, decoded again to look at.
    let blocks = renew_image::bc::encode_bc1(&base).unwrap();
    let back =
        renew_image::bc::decode_blocks(renew_image::texture::TextureFormat::Bc1, 256, 128, &blocks)
            .unwrap();
    let mut error = 0.0f64;
    for (have, want) in back.data().iter().zip(base.data()) {
        error += (f64::from(*have) - f64::from(*want)).powi(2);
    }
    let psnr = 10.0 * (255.0f64 * 255.0 / (error / base.data().len() as f64).max(1.0e-9)).log10();
    assert!(psnr > 28.0, "BC1 of a photograph: {psnr:.1} dB");
    let mut side_by_side = Image::new(512, 128, PixelFormat::Rgba8).unwrap();
    side_by_side.set_srgb(true);
    ops::blit(&mut side_by_side, &base, 0, 0);
    ops::blit(&mut side_by_side, &back, 256, 0);
    std::fs::write(
        out.join("pipeline-bc1.png"),
        encode_png(&side_by_side).unwrap(),
    )
    .unwrap();
}

#[test]
fn every_file_in_the_reference_directory_decodes_or_is_refused_by_name() {
    let Ok(root) = std::env::var("RENEW_TEST_IMAGE_DIR") else {
        return;
    };
    let mut counts = std::collections::BTreeMap::<String, (u32, u32)>::new();
    for path in files_under(Path::new(&root), 400) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Some(format) = sniff(&bytes) else {
            // A container (a binary glTF, say) may embed pictures whole:
            // try every place a PNG, JPEG or WebP signature appears.
            for at in 0..bytes.len().saturating_sub(8) {
                let rest = &bytes[at..];
                let webp = rest.starts_with(b"RIFF") && rest.get(8..12) == Some(b"WEBP");
                if webp
                    || rest.starts_with(&[0x89, b'P', b'N', b'G'])
                    || rest.starts_with(&[0xFF, 0xD8, 0xFF])
                {
                    let entry = counts.entry("embedded".to_string()).or_default();
                    match decode(rest) {
                        Ok(_) => entry.0 += 1,
                        Err(_) => entry.1 += 1,
                    }
                }
            }
            continue;
        };
        let entry = counts.entry(format!("{format:?}")).or_default();
        match decode(&bytes) {
            Ok(image) => {
                entry.0 += 1;
                assert_eq!(
                    image.data().len(),
                    image.width() as usize
                        * image.height() as usize
                        * image.format().bytes_per_pixel()
                );
                // A second decoder for the PNGs it can read: the narrow one.
                let narrow = (format == FileFormat::Png)
                    .then(|| renew_png::decode::decode(&bytes).ok())
                    .flatten();
                if let (Some(narrow), 1) = (narrow, image.format().bytes_per_channel()) {
                    let wide = ops::convert(&image, PixelFormat::Rgba8, image.is_srgb());
                    assert_eq!(wide.data(), narrow.pixels, "{}", path.display());
                }
            }
            Err(error) => {
                entry.1 += 1;
                assert_ne!(error.to_string(), "");
            }
        }
        // And no prefix of it panics.
        for keep in (0..bytes.len()).step_by(bytes.len() / 16 + 1) {
            let _ = decode(&bytes[..keep]);
        }
    }
    // Shown with `--nocapture`: how many of each format decoded and how
    // many were refused.
    println!("{counts:?}");
}
