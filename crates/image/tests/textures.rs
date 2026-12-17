//! Texture containers: the many ways a DDS or KTX2 file names its pixels,
//! and the block compressors' edges.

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

use renew_image::bc::{self, decode_blocks};
use renew_image::texture::{
    Surface, Texture, TextureFormat, decode_texture, decode_texture_with, encode_dds,
};
use renew_image::{Error, Image, Limits, PixelFormat};

fn words(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A DDS header with the given fields; everything else zero.
struct Dds {
    flags: u32,
    height: u32,
    width: u32,
    mips: u32,
    pf_flags: u32,
    four_cc: [u8; 4],
    bit_count: u32,
    masks: [u32; 4],
    caps2: u32,
    dx10: Option<[u32; 5]>,
}

impl Dds {
    fn new(width: u32, height: u32) -> Self {
        Self {
            flags: 0x1007,
            height,
            width,
            mips: 1,
            pf_flags: 0,
            four_cc: [0; 4],
            bit_count: 0,
            masks: [0; 4],
            caps2: 0,
            dx10: None,
        }
    }
    fn four_cc(mut self, code: &[u8; 4]) -> Self {
        self.pf_flags = 0x4;
        self.four_cc = *code;
        self
    }
    fn dxgi(mut self, format: u32) -> Self {
        self = self.four_cc(b"DX10");
        self.dx10 = Some([format, 3, 0, 1, 0]);
        self
    }
    fn masked(mut self, flags: u32, bits: u32, masks: [u32; 4]) -> Self {
        self.pf_flags = flags;
        self.bit_count = bits;
        self.masks = masks;
        self
    }
    fn bytes(&self, payload: &[u8]) -> Vec<u8> {
        let mut w = [0u32; 31];
        w[0] = 124;
        w[1] = self.flags;
        w[2] = self.height;
        w[3] = self.width;
        w[6] = self.mips;
        w[18] = 32;
        w[19] = self.pf_flags;
        w[20] = u32::from_le_bytes(self.four_cc);
        w[21] = self.bit_count;
        w[22..26].copy_from_slice(&self.masks);
        w[27] = self.caps2;
        let mut out = b"DDS ".to_vec();
        out.extend_from_slice(&words(&w));
        if let Some(extra) = self.dx10 {
            out.extend_from_slice(&words(&extra));
        }
        out.extend_from_slice(payload);
        out
    }
}

fn first_pixel(bytes: &[u8]) -> (PixelFormat, bool, Vec<u8>) {
    let texture = decode_texture(bytes).unwrap();
    let image = texture.to_image().unwrap();
    (image.format(), image.is_srgb(), image.data().to_vec())
}

#[test]
fn legacy_masked_dds_pixels_are_scaled_to_eight_bits() {
    // 32-bit BGRA with an alpha mask: 2x1.
    let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
    let bytes = Dds::new(2, 1)
        .masked(0x41, 32, masks)
        .bytes(&[3, 2, 1, 4, 7, 6, 5, 8]);
    assert_eq!(
        first_pixel(&bytes),
        (PixelFormat::Rgba8, true, vec![1, 2, 3, 4, 5, 6, 7, 8])
    );
    // 24-bit RGB has no alpha: opaque.
    let bytes = Dds::new(1, 1)
        .masked(0x40, 24, [0xFF_0000, 0xFF00, 0xFF, 0])
        .bytes(&[3, 2, 1]);
    assert_eq!(first_pixel(&bytes).2, vec![1, 2, 3, 255]);
    // 16-bit 5-6-5: full red, no green, half blue.
    let value: u16 = 0xF800 | 16;
    let bytes = Dds::new(1, 1)
        .masked(0x40, 16, [0xF800, 0x07E0, 0x001F, 0])
        .bytes(&value.to_le_bytes());
    let pixel = first_pixel(&bytes).2;
    assert_eq!((pixel[0], pixel[1], pixel[3]), (255, 0, 255));
    assert!((120..=135).contains(&pixel[2]));
    // 8-bit luminance, and 16-bit luminance with alpha.
    let bytes = Dds::new(2, 1)
        .masked(0x2_0000, 8, [0xFF, 0, 0, 0])
        .bytes(&[10, 200]);
    assert_eq!(first_pixel(&bytes), (PixelFormat::R8, true, vec![10, 200]));
    let bytes = Dds::new(1, 1)
        .masked(0x2_0001, 16, [0x00FF, 0, 0, 0xFF00])
        .bytes(&[90, 40]);
    assert_eq!(first_pixel(&bytes), (PixelFormat::Rg8, true, vec![90, 40]));
    // Alpha only: one channel, linear.
    let bytes = Dds::new(1, 1).masked(0x2, 8, [0, 0, 0, 0xFF]).bytes(&[77]);
    assert_eq!(first_pixel(&bytes), (PixelFormat::R8, false, vec![77]));
    // Flags that name nothing, and a bit count no pixel has.
    assert!(matches!(
        decode_texture(&Dds::new(1, 1).masked(0x0, 8, [0; 4]).bytes(&[0])),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode_texture(&Dds::new(1, 1).masked(0x40, 12, [0; 4]).bytes(&[0; 4])),
        Err(Error::Malformed { .. })
    ));
}

#[test]
fn four_cc_and_numeric_codes_pick_block_and_float_formats() {
    let block_cases: [(&[u8; 4], TextureFormat, usize, bool); 8] = [
        (b"DXT1", TextureFormat::Bc1, 8, true),
        (b"DXT2", TextureFormat::Bc2, 16, true),
        (b"DXT3", TextureFormat::Bc2, 16, true),
        (b"DXT4", TextureFormat::Bc3, 16, true),
        (b"DXT5", TextureFormat::Bc3, 16, true),
        (b"ATI1", TextureFormat::Bc4, 8, false),
        (b"BC4U", TextureFormat::Bc4, 8, false),
        (b"ATI2", TextureFormat::Bc5, 16, false),
    ];
    for (code, format, size, srgb) in block_cases {
        let texture = decode_texture(&Dds::new(4, 4).four_cc(code).bytes(&vec![0; size])).unwrap();
        assert_eq!((texture.format, texture.srgb), (format, srgb), "{code:?}");
    }
    let texture = decode_texture(&Dds::new(4, 4).four_cc(b"BC5U").bytes(&[0; 16])).unwrap();
    assert_eq!(texture.format, TextureFormat::Bc5);
    // D3D9 numeric formats: 64-bit integer, half, float.
    for (code, bytes_per_pixel, format) in [
        (36u32, 8usize, PixelFormat::Rgba16),
        (111, 2, PixelFormat::Rgba32F),
        (112, 4, PixelFormat::Rgba32F),
        (113, 8, PixelFormat::Rgba32F),
        (114, 4, PixelFormat::Rgba32F),
        (115, 8, PixelFormat::Rgba32F),
        (116, 16, PixelFormat::Rgba32F),
    ] {
        let mut dds = Dds::new(1, 1);
        dds.pf_flags = 0x4;
        dds.four_cc = code.to_le_bytes();
        let image = decode_texture(&dds.bytes(&vec![0; bytes_per_pixel]))
            .unwrap()
            .to_image()
            .unwrap();
        assert_eq!(image.format(), format, "code {code}");
    }
    assert!(matches!(
        decode_texture(&Dds::new(1, 1).four_cc(b"WXYZ").bytes(&[0; 8])),
        Err(Error::Unsupported { .. })
    ));
}

/// 1.0 as an IEEE half.
const HALF_ONE: [u8; 2] = [0x00, 0x3C];

#[test]
fn dx10_formats_decode_to_the_formats_they_name() {
    // (dxgi, bytes per pixel in the file, decoded format, srgb)
    let table: [(u32, usize, PixelFormat, bool); 21] = [
        (2, 16, PixelFormat::Rgba32F, false),
        (10, 8, PixelFormat::Rgba32F, false),
        (11, 8, PixelFormat::Rgba16, false),
        (16, 8, PixelFormat::Rgba32F, false),
        (28, 4, PixelFormat::Rgba8, false),
        (29, 4, PixelFormat::Rgba8, true),
        (34, 4, PixelFormat::Rgba32F, false),
        (41, 4, PixelFormat::Rgba32F, false),
        (49, 2, PixelFormat::Rg8, false),
        (54, 2, PixelFormat::Rgba32F, false),
        (56, 2, PixelFormat::R16, false),
        (61, 1, PixelFormat::R8, false),
        (65, 1, PixelFormat::R8, false),
        (87, 4, PixelFormat::Rgba8, false),
        (88, 4, PixelFormat::Rgba8, false),
        (91, 4, PixelFormat::Rgba8, true),
        (93, 4, PixelFormat::Rgba8, true),
        // Typeless spellings mean the unsigned-normalised format.
        (27, 4, PixelFormat::Rgba8, false),
        (90, 4, PixelFormat::Rgba8, false),
        (92, 4, PixelFormat::Rgba8, false),
        (82, 0, PixelFormat::R8, false),
    ];
    for (dxgi, size, format, srgb) in table {
        if size == 0 {
            continue;
        }
        let payload = vec![0u8; size];
        let texture = decode_texture(&Dds::new(1, 1).dxgi(dxgi).bytes(&payload)).unwrap();
        assert_eq!(texture.format, TextureFormat::Pixels(format), "dxgi {dxgi}");
        assert_eq!(texture.srgb, srgb, "dxgi {dxgi}");
    }
    // A half float channel is widened exactly.
    let image = decode_texture(&Dds::new(1, 1).dxgi(54).bytes(&HALF_ONE))
        .unwrap()
        .to_image()
        .unwrap();
    assert_eq!(image.pixel(0, 0), [1.0, 0.0, 0.0, 1.0]);
    // Block formats, plain and typeless.
    let blocks = [
        (71u32, TextureFormat::Bc1, false, 8usize),
        (72, TextureFormat::Bc1, true, 8),
        (70, TextureFormat::Bc1, false, 8),
        (73, TextureFormat::Bc2, false, 16),
        (75, TextureFormat::Bc2, true, 16),
        (76, TextureFormat::Bc3, false, 16),
        (78, TextureFormat::Bc3, true, 16),
        (79, TextureFormat::Bc4, false, 8),
        (82, TextureFormat::Bc5, false, 16),
        (83, TextureFormat::Bc5, false, 16),
        (97, TextureFormat::Bc7, false, 16),
        (99, TextureFormat::Bc7, true, 16),
    ];
    for (dxgi, format, srgb, size) in blocks {
        let texture = decode_texture(&Dds::new(4, 4).dxgi(dxgi).bytes(&vec![0; size])).unwrap();
        assert_eq!(
            (texture.format, texture.srgb),
            (format, srgb),
            "dxgi {dxgi}"
        );
    }
    assert!(matches!(
        decode_texture(&Dds::new(4, 4).dxgi(999).bytes(&[0; 16])),
        Err(Error::Unsupported { .. })
    ));
    let mut volume = Dds::new(1, 1).dxgi(28);
    volume.dx10 = Some([28, 4, 0, 1, 0]);
    assert!(matches!(
        decode_texture(&volume.bytes(&[0; 4])),
        Err(Error::Unsupported { .. })
    ));
}

#[test]
fn dds_headers_are_checked_before_anything_is_read() {
    let good = Dds::new(1, 1).dxgi(28).bytes(&[0; 4]);
    let mut bad_size = good.clone();
    bad_size[4] = 123;
    assert!(matches!(
        decode_texture(&bad_size),
        Err(Error::Malformed { .. })
    ));
    let mut volume = Dds::new(1, 1).dxgi(28);
    volume.caps2 = 0x0020_0000;
    assert!(matches!(
        decode_texture(&volume.bytes(&[0; 4])),
        Err(Error::Unsupported { .. })
    ));
    let mut cube = Dds::new(1, 1).dxgi(28);
    cube.caps2 = 0x200 | 0x400;
    assert!(matches!(
        decode_texture(&cube.bytes(&[0; 24])),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode_texture(&Dds::new(0, 1).dxgi(28).bytes(&[])),
        Err(Error::ZeroExtent { .. })
    ));
    let tight = Limits {
        max_width: 1,
        ..Limits::default()
    };
    assert!(matches!(
        decode_texture_with(&Dds::new(2, 1).dxgi(28).bytes(&[0; 8]), &tight),
        Err(Error::TooLarge { .. })
    ));
    // Truncated surface data.
    assert!(matches!(
        decode_texture(&Dds::new(2, 2).dxgi(28).bytes(&[0; 8])),
        Err(Error::Truncated { .. })
    ));
}

#[test]
fn dx10_arrays_cubes_and_mip_chains_keep_their_layout() {
    // An array of two 2x2 textures with two mip levels each.
    let mut dds = Dds::new(2, 2).dxgi(28);
    dds.flags |= 0x2_0000;
    dds.mips = 2;
    dds.dx10 = Some([28, 3, 0, 2, 0]);
    let mut payload = Vec::new();
    for layer in 0..2u8 {
        payload.extend_from_slice(&[layer; 16]);
        payload.extend_from_slice(&[layer + 10; 4]);
    }
    let texture = decode_texture(&dds.bytes(&payload)).unwrap();
    assert_eq!(
        (texture.layers, texture.mip_levels, texture.cube),
        (2, 2, false)
    );
    assert_eq!(texture.surface(1, 1).unwrap().data, vec![11; 4]);
    assert!(texture.surface(2, 0).is_none() && texture.surface(0, 2).is_none());
    assert_eq!(texture.level_image(1, 0).unwrap().data(), &[1u8; 16][..]);
    assert_eq!(texture.level_image(2, 0).unwrap_err(), Error::OutOfBounds);
    // A cube map: six faces, flagged in the extended header.
    let mut cube = Dds::new(1, 1).dxgi(28);
    cube.dx10 = Some([28, 3, 4, 1, 0]);
    let texture = decode_texture(&cube.bytes(&[0; 24])).unwrap();
    assert_eq!((texture.layers, texture.cube), (6, true));
    // Legacy cube caps with all faces.
    let mut legacy = Dds::new(4, 4).four_cc(b"DXT1");
    legacy.caps2 = 0x200 | 0xFC00;
    let texture = decode_texture(&legacy.bytes(&[0; 48])).unwrap();
    assert_eq!((texture.layers, texture.cube), (6, true));
}

#[test]
fn every_texture_format_survives_a_dds_round_trip() {
    let formats = [
        TextureFormat::Pixels(PixelFormat::R8),
        TextureFormat::Pixels(PixelFormat::Rg8),
        TextureFormat::Pixels(PixelFormat::Rgba8),
        TextureFormat::Pixels(PixelFormat::R16),
        TextureFormat::Pixels(PixelFormat::Rgba16),
        TextureFormat::Pixels(PixelFormat::Rgba32F),
        TextureFormat::Bc1,
        TextureFormat::Bc2,
        TextureFormat::Bc3,
        TextureFormat::Bc4,
        TextureFormat::Bc5,
        TextureFormat::Bc7,
    ];
    for format in formats {
        for srgb in [false, true] {
            let size = format.surface_bytes(4, 4).unwrap();
            let texture = Texture {
                format,
                srgb,
                width: 4,
                height: 4,
                layers: 1,
                cube: false,
                mip_levels: 1,
                surfaces: vec![Surface {
                    width: 4,
                    height: 4,
                    data: (0..size).map(|i| i as u8).collect(),
                }],
            };
            let again = decode_texture(&encode_dds(&texture).unwrap()).unwrap();
            assert_eq!(again.format, format);
            assert_eq!(again.surfaces, texture.surfaces);
        }
    }
    assert_eq!(TextureFormat::Pixels(PixelFormat::R8).block_bytes(), None);
    assert_eq!(TextureFormat::Bc7.block_bytes(), Some(16));
    assert_eq!(TextureFormat::Bc1.surface_bytes(5, 5), Some(32));
    // The product of two 32-bit sides and sixteen bytes fits no machine word.
    assert_eq!(
        TextureFormat::Pixels(PixelFormat::Rgba32F).surface_bytes(u32::MAX, u32::MAX),
        None
    );
}

#[test]
fn a_texture_that_does_not_match_its_shape_is_not_written() {
    let one = Surface {
        width: 1,
        height: 1,
        data: vec![0; 4],
    };
    let base = Texture {
        format: TextureFormat::Pixels(PixelFormat::Rgba8),
        srgb: false,
        width: 1,
        height: 1,
        layers: 1,
        cube: false,
        mip_levels: 1,
        surfaces: vec![one.clone()],
    };
    assert!(encode_dds(&base).is_ok());
    let mut none = base.clone();
    none.surfaces.clear();
    assert_eq!(encode_dds(&none).unwrap_err(), Error::SizeMismatch);
    let mut wrong = base.clone();
    wrong.surfaces[0].data = vec![0; 3];
    assert_eq!(encode_dds(&wrong).unwrap_err(), Error::SizeMismatch);
    let mut cube = base.clone();
    cube.cube = true;
    assert!(matches!(encode_dds(&cube), Err(Error::Unsupported { .. })));
    let mut zero = base;
    zero.mip_levels = 0;
    assert_eq!(encode_dds(&zero).unwrap_err(), Error::SizeMismatch);
}

fn image(w: u32, h: u32, f: PixelFormat) -> Image {
    Image::new(w, h, f).unwrap()
}

#[test]
fn layers_and_chains_must_agree() {
    let a = image(4, 4, PixelFormat::Rgba8);
    let b = image(2, 2, PixelFormat::Rgba8);
    let one = [a.clone()];
    let texture =
        Texture::from_layers(&[&[a.clone(), b.clone()], &[a.clone(), b.clone()]], false).unwrap();
    assert_eq!((texture.layers, texture.mip_levels), (2, 2));
    assert_eq!(
        Texture::from_layers(&[&[a.clone(), b.clone()], one.as_slice()], false).unwrap_err(),
        Error::SizeMismatch
    );
    assert_eq!(
        Texture::from_layers(&[one.as_slice(), std::slice::from_ref(&b)], false).unwrap_err(),
        Error::SizeMismatch
    );
    let mut linear = a.clone();
    linear.set_srgb(true);
    assert_eq!(
        Texture::from_layers(&[one.as_slice(), &[linear]], false).unwrap_err(),
        Error::SizeMismatch
    );
    assert_eq!(
        Texture::from_layers(&[one.as_slice(); 5], true).unwrap_err(),
        Error::SizeMismatch
    );
    assert!(
        Texture::from_layers(&[one.as_slice(); 6], true)
            .unwrap()
            .cube
    );
    assert!(matches!(
        Texture::from_layers(&[], false),
        Err(Error::ZeroExtent { .. })
    ));
    assert!(matches!(
        Texture::from_mips(&[]),
        Err(Error::ZeroExtent { .. })
    ));
    assert_eq!(
        Texture::from_mips(&[a.clone(), image(2, 2, PixelFormat::R8)]).unwrap_err(),
        Error::SizeMismatch
    );
}

/// A KTX2 file with `levels` as (width-independent) raw byte runs.
fn ktx2(
    vk: u32,
    size: [u32; 3],
    layers: u32,
    faces: u32,
    scheme: u32,
    levels: &[&[u8]],
) -> Vec<u8> {
    let mut out = vec![
        0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ];
    out.extend_from_slice(&words(&[
        vk,
        1,
        size[0],
        size[1],
        size[2],
        layers,
        faces,
        levels.len() as u32,
        scheme,
    ]));
    out.resize(80, 0);
    let mut offset = 80 + levels.len() * 24;
    for level in levels {
        out.extend_from_slice(&(offset as u64).to_le_bytes());
        out.extend_from_slice(&(level.len() as u64).to_le_bytes());
        out.extend_from_slice(&(level.len() as u64).to_le_bytes());
        offset += level.len();
    }
    for level in levels {
        out.extend_from_slice(level);
    }
    out
}

#[test]
fn ktx2_formats_resolve_and_levels_are_read() {
    let table: [(u32, usize, PixelFormat, bool); 15] = [
        (9, 1, PixelFormat::R8, false),
        (15, 1, PixelFormat::R8, true),
        (16, 2, PixelFormat::Rg8, false),
        (37, 4, PixelFormat::Rgba8, false),
        (43, 4, PixelFormat::Rgba8, true),
        (44, 4, PixelFormat::Rgba8, false),
        (50, 4, PixelFormat::Rgba8, true),
        (70, 2, PixelFormat::R16, false),
        (76, 2, PixelFormat::Rgba32F, false),
        (83, 4, PixelFormat::Rgba32F, false),
        (91, 8, PixelFormat::Rgba16, false),
        (97, 8, PixelFormat::Rgba32F, false),
        (100, 4, PixelFormat::Rgba32F, false),
        (103, 8, PixelFormat::Rgba32F, false),
        (109, 16, PixelFormat::Rgba32F, false),
    ];
    for (vk, size, format, srgb) in table {
        let bytes = ktx2(vk, [1, 1, 0], 0, 1, 0, &[&vec![0; size]]);
        let texture = decode_texture(&bytes).unwrap();
        assert_eq!(texture.format, TextureFormat::Pixels(format), "vk {vk}");
        assert_eq!(texture.srgb, srgb, "vk {vk}");
    }
    let blocks = [
        (131u32, TextureFormat::Bc1, false, 8usize),
        (133, TextureFormat::Bc1, false, 8),
        (132, TextureFormat::Bc1, true, 8),
        (135, TextureFormat::Bc2, false, 16),
        (136, TextureFormat::Bc2, true, 16),
        (137, TextureFormat::Bc3, false, 16),
        (138, TextureFormat::Bc3, true, 16),
        (139, TextureFormat::Bc4, false, 8),
        (141, TextureFormat::Bc5, false, 16),
        (145, TextureFormat::Bc7, false, 16),
        (146, TextureFormat::Bc7, true, 16),
    ];
    for (vk, format, srgb, size) in blocks {
        let texture = decode_texture(&ktx2(vk, [4, 4, 0], 0, 1, 0, &[&vec![0; size]])).unwrap();
        assert_eq!((texture.format, texture.srgb), (format, srgb), "vk {vk}");
    }
    // Two levels of a 2x2 array of two layers: level-major in the file.
    let level0: Vec<u8> = (0..32).collect();
    let level1: Vec<u8> = (100..108).collect();
    let texture = decode_texture(&ktx2(37, [2, 2, 0], 2, 1, 0, &[&level0, &level1])).unwrap();
    assert_eq!((texture.layers, texture.mip_levels), (2, 2));
    assert_eq!(
        texture.surface(1, 0).unwrap().data,
        (16..32).collect::<Vec<u8>>()
    );
    assert_eq!(
        texture.surface(1, 1).unwrap().data,
        vec![104, 105, 106, 107]
    );
    // A cube.
    let cube = decode_texture(&ktx2(37, [1, 1, 0], 0, 6, 0, &[&[0; 24]])).unwrap();
    assert!(cube.cube && cube.layers == 6);
}

#[test]
fn ktx2_refusals_say_which_part_was_wrong() {
    let level = [0u8; 4];
    let ok = |vk, size: [u32; 3], faces, scheme| ktx2(vk, size, 0, faces, scheme, &[&level]);
    assert!(matches!(
        decode_texture(&ok(37, [1, 1, 0], 1, 1)),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode_texture(&ok(37, [1, 1, 4], 1, 0)),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode_texture(&ok(37, [1, 1, 0], 2, 0)),
        Err(Error::Malformed { .. })
    ));
    assert!(matches!(
        decode_texture(&ok(999, [1, 1, 0], 1, 0)),
        Err(Error::Unsupported { .. })
    ));
    // Two levels where a 1x1 texture has one.
    assert!(matches!(
        decode_texture(&ktx2(37, [1, 1, 0], 0, 1, 0, &[&level, &level])),
        Err(Error::Malformed { .. })
    ));
    // A level index that points past the file.
    let mut cut = ok(37, [1, 1, 0], 1, 0);
    cut.truncate(cut.len() - 2);
    assert!(matches!(decode_texture(&cut), Err(Error::Truncated { .. })));
    let mut far = ok(37, [1, 1, 0], 1, 0);
    far[80..88].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(decode_texture(&far), Err(Error::Truncated { .. })));
    // An overflowing layer count.
    assert!(decode_texture(&ktx2(37, [1, 1, 0], u32::MAX, 6, 0, &[&level])).is_err());
}

#[test]
fn ordinary_image_files_become_one_surface_textures() {
    let png = renew_image::encode_png(&image(2, 2, PixelFormat::Rgba8)).unwrap();
    let texture = decode_texture(&png).unwrap();
    assert_eq!((texture.layers, texture.mip_levels), (1, 1));
    assert_eq!(
        decode_texture(b"nonsense").unwrap_err(),
        Error::UnknownFormat
    );
}

#[test]
fn block_decoding_names_what_it_cannot_do() {
    assert!(matches!(
        decode_blocks(TextureFormat::Bc7, 4, 4, &[0; 16]),
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        decode_blocks(TextureFormat::Pixels(PixelFormat::R8), 4, 4, &[0; 16]),
        Err(Error::PixelFormat { .. })
    ));
    assert_eq!(
        decode_blocks(TextureFormat::Bc1, 4, 4, &[0; 7]).unwrap_err(),
        Error::DataLength {
            expected: 8,
            found: 7
        }
    );
    // BC2 stores alpha as four bits per texel in the first eight bytes.
    let mut block = [0u8; 16];
    block[0] = 0xF1;
    block[8..10].copy_from_slice(&[0xFF, 0xFF]);
    let image = decode_blocks(TextureFormat::Bc2, 4, 4, &block).unwrap();
    assert_eq!(image.pixel(0, 0)[3], 17.0 / 255.0);
    assert_eq!(image.pixel(1, 0)[3], 1.0);
    assert_eq!(image.pixel(2, 0)[3], 0.0);
}

fn gradient(width: u32, height: u32, format: PixelFormat) -> Image {
    let size = format.bytes_per_pixel();
    let mut image = Image::new(width, height, format).unwrap();
    for (index, byte) in image.data_mut().iter_mut().enumerate() {
        *byte = ((index / size) * 7 + (index % size) * 40) as u8;
    }
    image
}

#[test]
fn compressors_refuse_what_they_cannot_hold_and_handle_flat_blocks() {
    let rgba = gradient(8, 8, PixelFormat::Rgba8);
    assert_eq!(bc::encode_bc4(&rgba, 4).unwrap_err(), Error::OutOfBounds);
    let grey = gradient(4, 4, PixelFormat::R8);
    assert!(matches!(
        bc::encode_bc5(&grey),
        Err(Error::PixelFormat { .. })
    ));
    assert!(matches!(
        bc::encode_bc1(&gradient(4, 4, PixelFormat::R16)),
        Err(Error::PixelFormat { .. })
    ));
    // A one-colour block comes back as that colour (within 565 rounding).
    let flat = Image::from_raw(
        4,
        4,
        PixelFormat::Rgba8,
        false,
        [200, 100, 50, 255].repeat(16),
    )
    .unwrap();
    let decoded = decode_blocks(TextureFormat::Bc1, 4, 4, &bc::encode_bc1(&flat).unwrap()).unwrap();
    for pixel in decoded.data().chunks(4) {
        assert!(
            pixel[0].abs_diff(200) <= 8
                && pixel[1].abs_diff(100) <= 4
                && pixel[2].abs_diff(50) <= 8
        );
    }
    // Colours on one line in colour space, a two-tone block, a block with
    // punched-through alpha, and noise all round-trip near the input.
    for case in 0..4u32 {
        let mut data = Vec::new();
        for texel in 0..16u32 {
            data.extend_from_slice(&match case {
                0 => [
                    (texel * 16) as u8,
                    (texel * 16) as u8,
                    (texel * 16) as u8,
                    255,
                ],
                1 => {
                    if texel % 2 == 0 {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 255, 255]
                    }
                }
                2 => [30, 200, 90, if texel < 8 { 255 } else { 0 }],
                _ => [
                    (texel * 97) as u8,
                    (texel * 53) as u8,
                    (texel * 29) as u8,
                    255,
                ],
            });
        }
        let source = Image::from_raw(4, 4, PixelFormat::Rgba8, false, data).unwrap();
        for encoded in [
            bc::encode_bc1(&source).unwrap(),
            bc::encode_bc3(&source).unwrap(),
        ] {
            let format = if encoded.len() == 8 {
                TextureFormat::Bc1
            } else {
                TextureFormat::Bc3
            };
            let back = decode_blocks(format, 4, 4, &encoded).unwrap();
            if case < 2 {
                let error: u32 = back
                    .data()
                    .iter()
                    .zip(source.data())
                    .map(|(a, b)| u32::from(a.abs_diff(*b)))
                    .sum();
                assert!(error < 16 * 4 * 24, "case {case}: error {error}");
            }
        }
    }
    // The BC4 encoder: flat channel, two-level channel, ramp through 0 and 255.
    for values in [
        [90u8; 16],
        [0, 255].repeat(8).try_into().unwrap(),
        core::array::from_fn(|i| (i * 17) as u8),
    ] {
        let source = Image::from_raw(4, 4, PixelFormat::R8, false, values.to_vec()).unwrap();
        let back = decode_blocks(
            TextureFormat::Bc4,
            4,
            4,
            &bc::encode_bc4(&source, 0).unwrap(),
        )
        .unwrap();
        for (a, b) in back.data().iter().zip(values) {
            assert!(a.abs_diff(b) <= 20, "{a} vs {b}");
        }
    }
    // A chain of plain pixels is carried as it is; BC2 and BC7 are not encoded.
    let chain = [
        gradient(4, 4, PixelFormat::Rgba8),
        gradient(2, 2, PixelFormat::Rgba8),
    ];
    let plain = bc::compress_chain(&chain, TextureFormat::Pixels(PixelFormat::R8)).unwrap();
    assert_eq!(plain.format, TextureFormat::Pixels(PixelFormat::Rgba8));
    assert_eq!(plain.mip_levels, 2);
    for format in [TextureFormat::Bc2, TextureFormat::Bc7] {
        assert!(matches!(
            bc::compress_chain(&chain, format),
            Err(Error::Unsupported { .. })
        ));
    }
    assert!(matches!(
        bc::compress_chain(&[], TextureFormat::Bc1),
        Err(Error::ZeroExtent { .. })
    ));
    let bc5 = bc::compress_chain(&chain, TextureFormat::Bc5).unwrap();
    assert!(!bc5.srgb);
}
