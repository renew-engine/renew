//! Image codec and processing timings over one synthetic 1024 x 1024
//! RGBA picture: decoding it from PNG, QOI and TGA (encoded once, up
//! front, by the same crate), a full mip chain, and a half-size resize.
//!
//! Throughput is reported in bytes of decoded pixels (4 MiB per
//! picture), so the numbers read as decoded megabytes per second.
//!
//! The picture is a smooth gradient with seeded noise in its low bits:
//! compressible like a real texture, without the long flat runs that
//! would flatter a run-length coder.

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use renew_image::ops::{self, Filter, MipOptions};
use renew_image::{Image, PixelFormat, decode, encode_png, encode_qoi, encode_tga};

const SIDE: u32 = 1024;

fn picture() -> Option<Image> {
    let mut image = Image::new(SIDE, SIDE, PixelFormat::Rgba8).ok()?;
    let mut state = 0x2545_F491_u32;
    let (pixels, _) = image.data_mut().as_chunks_mut::<4>();
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let column = u32::try_from(index).ok()? % SIDE;
        let row = u32::try_from(index).ok()? / SIDE;
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let noise = state.to_le_bytes();
        let red = u8::try_from(column * 255 / SIDE).ok()?;
        let green = u8::try_from(row * 255 / SIDE).ok()?;
        let blue = u8::try_from((column + row) * 127 / SIDE).ok()?;
        *pixel = [
            red ^ (noise[0] & 7),
            green ^ (noise[1] & 7),
            blue ^ (noise[2] & 7),
            255,
        ];
    }
    Some(image)
}

fn image(c: &mut Criterion) {
    let source = picture();
    assert!(source.is_some(), "the benchmark picture must build");
    let Some(source) = source else {
        return;
    };
    let bytes = u64::from(SIDE * SIDE * 4);
    let mut group = c.benchmark_group("image_decode_1024");
    group.throughput(Throughput::Bytes(bytes));
    for (name, file) in [
        ("png", encode_png(&source)),
        ("qoi", encode_qoi(&source)),
        ("tga_rle", encode_tga(&source, true)),
    ] {
        assert!(
            file.is_ok(),
            "encoding the benchmark picture as {name} must succeed"
        );
        let Ok(file) = file else {
            return;
        };
        group.bench_function(name, |b| b.iter(|| decode(black_box(&file))));
    }
    group.finish();

    c.bench_function("image_mip_chain_1024", |b| {
        b.iter(|| ops::mip_chain(black_box(&source), &MipOptions::default()));
    });
    c.bench_function("image_resize_1024_to_512", |b| {
        b.iter(|| ops::resize(black_box(&source), SIDE / 2, SIDE / 2, Filter::Bilinear));
    });
}

criterion_group!(benches, image);
criterion_main!(benches);
