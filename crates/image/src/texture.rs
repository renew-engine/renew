//! GPU texture containers: DDS and KTX2, with every mip level and with
//! block-compressed data carried as blocks.
//!
//! An [`Image`] is one rectangle of pixels. A [`Texture`] is what a file
//! made for a GPU holds: a format that may be block-compressed, a mip
//! chain, and several layers (array elements or the six faces of a cube).
//! Uncompressed data is converted to one of the crate's [`PixelFormat`]s;
//! BC1, BC2, BC3, BC4, BC5 and BC7 blocks are handed over untouched, ready
//! to upload.

use crate::codec::{FileFormat, Limits, Reader, scale_to_8};
use crate::{Error, Image, PixelFormat};

/// How a texture's surfaces are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    /// Plain pixels in one of the image formats.
    Pixels(PixelFormat),
    /// BC1 (DXT1): 8-byte blocks, RGB with optional 1-bit alpha.
    Bc1,
    /// BC2 (DXT3): 16-byte blocks, RGB with 4-bit alpha.
    Bc2,
    /// BC3 (DXT5): 16-byte blocks, RGB with interpolated alpha.
    Bc3,
    /// BC4: 8-byte blocks, one unsigned channel.
    Bc4,
    /// BC5: 16-byte blocks, two unsigned channels.
    Bc5,
    /// BC7: 16-byte blocks, RGBA.
    Bc7,
}

impl TextureFormat {
    /// Bytes per 4×4 block, or `None` for plain pixels.
    #[must_use]
    pub const fn block_bytes(self) -> Option<usize> {
        match self {
            Self::Pixels(_) => None,
            Self::Bc1 | Self::Bc4 => Some(8),
            Self::Bc2 | Self::Bc3 | Self::Bc5 | Self::Bc7 => Some(16),
        }
    }

    /// Bytes one surface of `width` × `height` occupies; `None` when the
    /// product does not fit in memory.
    #[must_use]
    pub fn surface_bytes(self, width: u32, height: u32) -> Option<usize> {
        let (width, height) = (width as usize, height as usize);
        match self {
            Self::Pixels(format) => width
                .checked_mul(height)?
                .checked_mul(format.bytes_per_pixel()),
            _ => width
                .div_ceil(4)
                .checked_mul(height.div_ceil(4))?
                .checked_mul(self.block_bytes().unwrap_or(16)),
        }
    }
}

/// One mip level of one layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surface {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// Pixels row-major from the top, or blocks row-major from the top-left
    /// block.
    pub data: Vec<u8>,
}

/// A texture: a format, a mip chain and one or more layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texture {
    /// How every surface is stored.
    pub format: TextureFormat,
    /// Whether colour channels are sRGB-encoded. Older DDS files cannot
    /// say; for those this is `true` for colour formats and `false` for
    /// one- and two-channel and float data.
    pub srgb: bool,
    /// Width of the largest level.
    pub width: u32,
    /// Height of the largest level.
    pub height: u32,
    /// Array layers, counting each cube face as a layer.
    pub layers: u32,
    /// Whether the layers are cube faces, six per cube, in the order +X,
    /// −X, +Y, −Y, +Z, −Z.
    pub cube: bool,
    /// Mip levels per layer.
    pub mip_levels: u32,
    /// `layers * mip_levels` surfaces; the one for `(layer, mip)` is at
    /// `layer * mip_levels + mip`.
    pub surfaces: Vec<Surface>,
}

impl Texture {
    /// The surface of one layer at one mip level.
    #[must_use]
    pub fn surface(&self, layer: u32, mip: u32) -> Option<&Surface> {
        if layer >= self.layers || mip >= self.mip_levels {
            return None;
        }
        self.surfaces
            .get(layer as usize * self.mip_levels as usize + mip as usize)
    }

    /// One surface as an image, decompressing BC1 to BC5.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfBounds`] for a surface the texture does not have and
    /// [`Error::Unsupported`] for BC7, which is carried but not decoded.
    pub fn level_image(&self, layer: u32, mip: u32) -> Result<Image, Error> {
        let surface = self.surface(layer, mip).ok_or(Error::OutOfBounds)?;
        match self.format {
            TextureFormat::Pixels(format) => Image::from_raw(
                surface.width,
                surface.height,
                format,
                self.srgb,
                surface.data.clone(),
            ),
            format => {
                let mut image =
                    crate::bc::decode_blocks(format, surface.width, surface.height, &surface.data)?;
                image.set_srgb(self.srgb);
                Ok(image)
            }
        }
    }

    /// The largest level of the first layer as an image.
    ///
    /// # Errors
    ///
    /// As [`Self::level_image`].
    pub fn to_image(&self) -> Result<Image, Error> {
        self.level_image(0, 0)
    }

    /// A texture of several layers — array elements, or the six faces of
    /// each cube when `cube` is set — from one mip chain per layer, each
    /// largest first.
    ///
    /// # Errors
    ///
    /// [`Error::ZeroExtent`] when there are no layers or a chain is empty,
    /// and [`Error::SizeMismatch`] when the chains differ in length, size
    /// or format, or a cube's layer count is not a multiple of six.
    pub fn from_layers(layers: &[&[Image]], cube: bool) -> Result<Self, Error> {
        let mut texture: Option<Self> = None;
        for chain in layers {
            let layer = Self::from_mips(chain)?;
            match &mut texture {
                None => texture = Some(layer),
                Some(whole) => {
                    let same = whole.format == layer.format
                        && whole.srgb == layer.srgb
                        && whole.mip_levels == layer.mip_levels
                        && whole
                            .surfaces
                            .iter()
                            .zip(&layer.surfaces)
                            .all(|(a, b)| (a.width, a.height) == (b.width, b.height));
                    if !same {
                        return Err(Error::SizeMismatch);
                    }
                    whole.layers += 1;
                    whole.surfaces.extend(layer.surfaces);
                }
            }
        }
        let mut texture = texture.ok_or(Error::ZeroExtent {
            width: 0,
            height: 0,
        })?;
        if cube && texture.layers % 6 != 0 {
            return Err(Error::SizeMismatch);
        }
        texture.cube = cube;
        Ok(texture)
    }

    /// A one-layer texture from a mip chain of plain images, largest first.
    ///
    /// # Errors
    ///
    /// [`Error::ZeroExtent`] for an empty chain and [`Error::SizeMismatch`]
    /// when the images differ in format.
    pub fn from_mips(mips: &[Image]) -> Result<Self, Error> {
        let first = mips.first().ok_or(Error::ZeroExtent {
            width: 0,
            height: 0,
        })?;
        if mips.iter().any(|mip| mip.format() != first.format()) {
            return Err(Error::SizeMismatch);
        }
        Ok(Self {
            format: TextureFormat::Pixels(first.format()),
            srgb: first.is_srgb(),
            width: first.width(),
            height: first.height(),
            layers: 1,
            cube: false,
            mip_levels: mips.len() as u32,
            surfaces: mips
                .iter()
                .map(|mip| Surface {
                    width: mip.width(),
                    height: mip.height(),
                    data: mip.data().to_vec(),
                })
                .collect(),
        })
    }
}

/// Decode a texture file with the default limits.
///
/// DDS and KTX2 keep their layers and mip levels. Any other supported
/// image file becomes a texture of one surface.
///
/// # Errors
///
/// [`Error::UnknownFormat`], or what the format's decoder reports.
pub fn decode_texture(bytes: &[u8]) -> Result<Texture, Error> {
    decode_texture_with(bytes, &Limits::default())
}

/// Decode a texture file.
///
/// # Errors
///
/// As [`decode_texture`], plus [`Error::TooLarge`] past the limits.
pub fn decode_texture_with(bytes: &[u8], limits: &Limits) -> Result<Texture, Error> {
    match crate::codec::sniff(bytes) {
        Some(FileFormat::Dds) => decode_dds(bytes, limits),
        Some(FileFormat::Ktx2) => decode_ktx2(bytes, limits),
        Some(_) => {
            let options = crate::DecodeOptions {
                limits: *limits,
                apply_orientation: false,
            };
            let image = crate::decode_with(bytes, &options)?.image;
            Texture::from_mips(&[image])
        }
        None => Err(Error::UnknownFormat),
    }
}

/// How the bytes of an uncompressed surface in a file become pixels.
#[derive(Clone, Copy)]
enum Source {
    /// Already in the target layout.
    Direct,
    /// Blue, green, red, then alpha or padding.
    Bgra { opaque: bool },
    /// Fields picked out of a little-endian value by bit masks.
    Masked {
        bytes: usize,
        masks: [u32; 4],
        luminance: bool,
    },
    /// Half floats, this many channels.
    Half(usize),
    /// Floats, fewer than four channels.
    Float(usize),
}

impl Source {
    /// Bytes per pixel in the file.
    const fn bytes(self, target: PixelFormat) -> usize {
        match self {
            Self::Direct => target.bytes_per_pixel(),
            Self::Bgra { .. } => 4,
            Self::Masked { bytes, .. } => bytes,
            Self::Half(channels) => channels * 2,
            Self::Float(channels) => channels * 4,
        }
    }

    /// Convert one surface.
    fn convert(self, data: &[u8], target: PixelFormat) -> Vec<u8> {
        let size = self.bytes(target);
        let mut out = Vec::with_capacity(data.len() / size.max(1) * target.bytes_per_pixel());
        match self {
            Self::Direct => out.extend_from_slice(data),
            Self::Bgra { opaque } => {
                for pixel in data.chunks_exact(4) {
                    out.extend_from_slice(&[
                        pixel[2],
                        pixel[1],
                        pixel[0],
                        if opaque { 255 } else { pixel[3] },
                    ]);
                }
            }
            Self::Masked {
                bytes,
                masks,
                luminance,
            } => {
                let field = |value: u32, mask: u32| -> u8 {
                    if mask == 0 {
                        return 0;
                    }
                    let shift = mask.trailing_zeros();
                    let bits = (mask >> shift).trailing_ones();
                    scale_to_8((value >> shift) & (u32::MAX >> (32 - bits)), bits)
                };
                for pixel in data.chunks_exact(bytes) {
                    let mut raw = [0u8; 4];
                    raw[..bytes].copy_from_slice(pixel);
                    let value = u32::from_le_bytes(raw);
                    let alpha = if masks[3] == 0 {
                        255
                    } else {
                        field(value, masks[3])
                    };
                    match target {
                        PixelFormat::R8 => {
                            out.push(if luminance {
                                field(value, masks[0])
                            } else {
                                field(value, masks[3])
                            });
                        }
                        PixelFormat::Rg8 => out.extend_from_slice(&[field(value, masks[0]), alpha]),
                        _ => out.extend_from_slice(&[
                            field(value, masks[0]),
                            field(value, masks[1]),
                            field(value, masks[2]),
                            alpha,
                        ]),
                    }
                }
            }
            Self::Half(channels) | Self::Float(channels) => {
                let half = matches!(self, Self::Half(_));
                for pixel in data.chunks_exact(size) {
                    let mut value = [0.0f32, 0.0, 0.0, 1.0];
                    for (channel, slot) in value.iter_mut().enumerate().take(channels) {
                        *slot = if half {
                            half_to_f32(u16::from_le_bytes([
                                pixel[channel * 2],
                                pixel[channel * 2 + 1],
                            ]))
                        } else {
                            let at = channel * 4;
                            f32::from_le_bytes([
                                pixel[at],
                                pixel[at + 1],
                                pixel[at + 2],
                                pixel[at + 3],
                            ])
                        };
                    }
                    for channel in value {
                        out.extend_from_slice(&channel.to_le_bytes());
                    }
                }
            }
        }
        out
    }
}

/// An IEEE half float as a single.
pub(crate) fn half_to_f32(half: u16) -> f32 {
    let exponent = i32::from((half >> 10) & 31);
    let mantissa = f32::from(half & 1023);
    let magnitude = match exponent {
        0 => mantissa * 2.0f32.powi(-24),
        31 if mantissa == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + mantissa / 1024.0) * 2.0f32.powi(exponent - 15),
    };
    if half & 0x8000 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// What a file's format field resolved to.
struct Resolved {
    format: TextureFormat,
    srgb: bool,
    source: Source,
}

// Wrapped so every arm of the format tables reads the same way.
#[allow(clippy::unnecessary_wraps)]
const fn plain(format: PixelFormat, srgb: bool, source: Source) -> Option<Resolved> {
    Some(Resolved {
        format: TextureFormat::Pixels(format),
        srgb,
        source,
    })
}

#[allow(clippy::unnecessary_wraps)]
const fn blocks(format: TextureFormat, srgb: bool) -> Option<Resolved> {
    Some(Resolved {
        format,
        srgb,
        source: Source::Direct,
    })
}

/// A `DXGI_FORMAT` number.
fn from_dxgi(format: u32) -> Option<Resolved> {
    use PixelFormat::{R8, R16, Rg8, Rgba8, Rgba16, Rgba32F};
    // Typeless formats leave the interpretation to the reader; a file can
    // only mean the unsigned-normalised one.
    let format = match format {
        27 => 28,
        70 => 71,
        73 => 74,
        76 => 77,
        79 => 80,
        82 => 83,
        90 => 87,
        92 => 88,
        97 => 98,
        other => other,
    };
    match format {
        2 => plain(Rgba32F, false, Source::Direct),
        10 => plain(Rgba32F, false, Source::Half(4)),
        11 => plain(Rgba16, false, Source::Direct),
        16 => plain(Rgba32F, false, Source::Float(2)),
        28 => plain(Rgba8, false, Source::Direct),
        29 => plain(Rgba8, true, Source::Direct),
        34 => plain(Rgba32F, false, Source::Half(2)),
        41 => plain(Rgba32F, false, Source::Float(1)),
        49 => plain(Rg8, false, Source::Direct),
        54 => plain(Rgba32F, false, Source::Half(1)),
        56 => plain(R16, false, Source::Direct),
        61 | 65 => plain(R8, false, Source::Direct),
        71 => blocks(TextureFormat::Bc1, false),
        72 => blocks(TextureFormat::Bc1, true),
        74 => blocks(TextureFormat::Bc2, false),
        75 => blocks(TextureFormat::Bc2, true),
        77 => blocks(TextureFormat::Bc3, false),
        78 => blocks(TextureFormat::Bc3, true),
        80 => blocks(TextureFormat::Bc4, false),
        83 => blocks(TextureFormat::Bc5, false),
        87 => plain(Rgba8, false, Source::Bgra { opaque: false }),
        88 => plain(Rgba8, false, Source::Bgra { opaque: true }),
        91 => plain(Rgba8, true, Source::Bgra { opaque: false }),
        93 => plain(Rgba8, true, Source::Bgra { opaque: true }),
        98 => blocks(TextureFormat::Bc7, false),
        99 => blocks(TextureFormat::Bc7, true),
        _ => None,
    }
}

/// A Vulkan `VkFormat` number.
fn from_vulkan(format: u32) -> Option<Resolved> {
    use PixelFormat::{R8, R16, Rg8, Rgba8, Rgba16, Rgba32F};
    match format {
        9 => plain(R8, false, Source::Direct),
        15 => plain(R8, true, Source::Direct),
        16 => plain(Rg8, false, Source::Direct),
        37 => plain(Rgba8, false, Source::Direct),
        43 => plain(Rgba8, true, Source::Direct),
        44 => plain(Rgba8, false, Source::Bgra { opaque: false }),
        50 => plain(Rgba8, true, Source::Bgra { opaque: false }),
        70 => plain(R16, false, Source::Direct),
        76 => plain(Rgba32F, false, Source::Half(1)),
        83 => plain(Rgba32F, false, Source::Half(2)),
        91 => plain(Rgba16, false, Source::Direct),
        97 => plain(Rgba32F, false, Source::Half(4)),
        100 => plain(Rgba32F, false, Source::Float(1)),
        103 => plain(Rgba32F, false, Source::Float(2)),
        109 => plain(Rgba32F, false, Source::Direct),
        131 | 133 => blocks(TextureFormat::Bc1, false),
        132 | 134 => blocks(TextureFormat::Bc1, true),
        135 => blocks(TextureFormat::Bc2, false),
        136 => blocks(TextureFormat::Bc2, true),
        137 => blocks(TextureFormat::Bc3, false),
        138 => blocks(TextureFormat::Bc3, true),
        139 => blocks(TextureFormat::Bc4, false),
        141 => blocks(TextureFormat::Bc5, false),
        145 => blocks(TextureFormat::Bc7, false),
        146 => blocks(TextureFormat::Bc7, true),
        _ => None,
    }
}

/// The dimensions of mip `level` of a `width` × `height` texture.
fn level_size(width: u32, height: u32, level: u32) -> (u32, u32) {
    (
        width.checked_shr(level).unwrap_or(0).max(1),
        height.checked_shr(level).unwrap_or(0).max(1),
    )
}

/// Validate a texture's shape against the limits and say how many bytes
/// its surfaces hold in the file.
fn check_shape(
    limits: &Limits,
    resolved: &Resolved,
    width: u32,
    height: u32,
    layers: u32,
    mips: u32,
) -> Result<(), Error> {
    let too_large = Error::TooLarge { width, height };
    if width == 0 || height == 0 {
        return Err(Error::ZeroExtent { width, height });
    }
    if width > limits.max_width || height > limits.max_height || layers > 4096 {
        return Err(too_large);
    }
    let mut total = 0usize;
    for level in 0..mips {
        let (w, h) = level_size(width, height, level);
        let bytes = match resolved.format {
            TextureFormat::Pixels(format) => {
                // The larger of the file's and the decoded size.
                let file = resolved.source.bytes(format).max(format.bytes_per_pixel());
                (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|n| n.checked_mul(file))
            }
            format => format.surface_bytes(w, h),
        };
        total = bytes
            .and_then(|bytes| bytes.checked_mul(layers as usize))
            .and_then(|bytes| bytes.checked_add(total))
            .filter(|total| *total <= limits.max_bytes)
            .ok_or(too_large)?;
    }
    Ok(())
}

/// Read one surface of `width` × `height` from the reader.
fn read_surface(
    reader: &mut Reader<'_>,
    resolved: &Resolved,
    width: u32,
    height: u32,
) -> Result<Surface, Error> {
    let data = match resolved.format {
        TextureFormat::Pixels(format) => {
            let bytes = width as usize * height as usize * resolved.source.bytes(format);
            resolved.source.convert(reader.bytes(bytes)?, format)
        }
        format => {
            let bytes = format
                .surface_bytes(width, height)
                .ok_or(Error::TooLarge { width, height })?;
            reader.bytes(bytes)?.to_vec()
        }
    };
    Ok(Surface {
        width,
        height,
        data,
    })
}

// The header's three generations of pixel-format description, in the
// order a reader has to try them.
#[allow(clippy::too_many_lines)]
/// Channel masks of a legacy DDS pixel format, with every mask that has no
/// bit inside the pixel's `bit_count` bits replaced by where that channel
/// conventionally sits at that size (red, green, blue, alpha; luminance in
/// the red slot).
fn mask_fallback(masks: [u32; 4], bit_count: u32, luminance: bool) -> [u32; 4] {
    let inside = u32::MAX >> (32 - bit_count.clamp(1, 32));
    let alpha = masks[3] != 0;
    let conventional: [u32; 4] = match (luminance, bit_count) {
        (true, 8) if alpha => [0x0F, 0, 0, 0xF0],
        (true, 8) => [0xFF, 0, 0, 0],
        (true, _) if alpha => [0x00FF, 0, 0, 0xFF00],
        (true, _) => [0xFFFF, 0, 0, 0],
        (false, 8) => [0, 0, 0, 0xFF],
        (false, 16) if alpha => [0x7C00, 0x03E0, 0x001F, 0x8000],
        (false, 16) => [0xF800, 0x07E0, 0x001F, 0],
        (false, _) => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000],
    };
    let mut out = masks;
    for (mask, fallback) in out.iter_mut().zip(conventional) {
        if *mask != 0 && *mask & inside == 0 {
            *mask = fallback & inside;
        } else {
            *mask &= inside;
        }
    }
    out
}

// The header's fields in file order, then the surfaces; apart, the stages
// would pass the same dozen locals along.
#[allow(clippy::too_many_lines)]
fn decode_dds(bytes: &[u8], limits: &Limits) -> Result<Texture, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Dds);
    reader.skip(4)?;
    let mut words = [0u32; 31];
    for word in &mut words {
        *word = reader.u32_le()?;
    }
    // The header as 31 little-endian words: size, flags, height, width,
    // pitch, depth, mips, 11 reserved, the 8-word pixel format, 4 caps.
    let (flags, height, width, mips) = (words[1], words[2], words[3], words[6]);
    let (pf_size, pf_flags, four_cc, bit_count) = (words[18], words[19], words[20], words[21]);
    let masks = [words[22], words[23], words[24], words[25]];
    let caps2 = words[27];
    if words[0] != 124 || pf_size != 32 {
        return Err(reader.malformed("header size"));
    }
    if caps2 & 0x0020_0000 != 0 {
        return Err(reader.unsupported("volume textures"));
    }
    let mut cube = caps2 & 0x200 != 0;
    if cube && caps2 & 0xFC00 != 0xFC00 {
        return Err(reader.unsupported("cube maps with missing faces"));
    }
    let mut arrays = 1u32;

    let resolved = if pf_flags & 0x4 != 0 {
        match &four_cc.to_le_bytes() {
            b"DX10" => {
                let dxgi = reader.u32_le()?;
                let dimension = reader.u32_le()?;
                let misc = reader.u32_le()?;
                arrays = reader.u32_le()?.max(1);
                reader.skip(4)?;
                if dimension != 3 {
                    return Err(reader.unsupported("resources other than 2D textures"));
                }
                cube = misc & 0x4 != 0;
                Some(from_dxgi(dxgi).ok_or(reader.unsupported("DXGI format"))?)
            }
            b"DXT1" => blocks(TextureFormat::Bc1, true),
            b"DXT2" | b"DXT3" => blocks(TextureFormat::Bc2, true),
            b"DXT4" | b"DXT5" => blocks(TextureFormat::Bc3, true),
            b"ATI1" | b"BC4U" => blocks(TextureFormat::Bc4, false),
            b"ATI2" | b"BC5U" => blocks(TextureFormat::Bc5, false),
            _ => match four_cc {
                36 => plain(PixelFormat::Rgba16, false, Source::Direct),
                111 => plain(PixelFormat::Rgba32F, false, Source::Half(1)),
                112 => plain(PixelFormat::Rgba32F, false, Source::Half(2)),
                113 => plain(PixelFormat::Rgba32F, false, Source::Half(4)),
                114 => plain(PixelFormat::Rgba32F, false, Source::Float(1)),
                115 => plain(PixelFormat::Rgba32F, false, Source::Float(2)),
                116 => plain(PixelFormat::Rgba32F, false, Source::Direct),
                _ => None,
            },
        }
        .ok_or(reader.unsupported("FourCC pixel format"))?
    } else {
        if !matches!(bit_count, 8 | 16 | 24 | 32) {
            return Err(reader.malformed("bit count"));
        }
        let pixel_bytes = bit_count as usize / 8;
        let has_alpha = pf_flags & 0x1 != 0 && masks[3] != 0;
        let luminance = pf_flags & 0x0002_0000 != 0;
        let masks = [
            masks[0],
            masks[1],
            masks[2],
            if has_alpha || pf_flags & 0x2 != 0 {
                masks[3]
            } else {
                0
            },
        ];
        // Some writers put a mask where the pixel has no bits (an 8-bit
        // luminance mask of FF000000); such a channel is read from where
        // the layout conventionally keeps it, not as zero.
        let masks = mask_fallback(masks, bit_count, luminance);
        let source = Source::Masked {
            bytes: pixel_bytes,
            masks,
            luminance,
        };
        if luminance && has_alpha {
            plain(PixelFormat::Rg8, true, source)
        } else if luminance {
            plain(PixelFormat::R8, true, source)
        } else if pf_flags & 0x40 != 0 {
            plain(PixelFormat::Rgba8, true, source)
        } else if pf_flags & 0x2 != 0 {
            plain(PixelFormat::R8, false, source)
        } else {
            None
        }
        .ok_or(reader.unsupported("pixel format flags"))?
    };

    let faces = if cube { 6 } else { 1 };
    let layers = arrays
        .checked_mul(faces)
        .ok_or(reader.malformed("array size"))?;
    let most = 32 - width.max(height).leading_zeros();
    let mips = if flags & 0x0002_0000 != 0 {
        mips.clamp(1, most.max(1))
    } else {
        1
    };
    check_shape(limits, &resolved, width, height, layers, mips)?;

    let mut surfaces = Vec::with_capacity(layers as usize * mips as usize);
    for _ in 0..layers {
        for level in 0..mips {
            let (w, h) = level_size(width, height, level);
            surfaces.push(read_surface(&mut reader, &resolved, w, h)?);
        }
    }
    Ok(Texture {
        format: resolved.format,
        srgb: resolved.srgb,
        width,
        height,
        layers,
        cube,
        mip_levels: mips,
        surfaces,
    })
}

fn decode_ktx2(bytes: &[u8], limits: &Limits) -> Result<Texture, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Ktx2);
    reader.skip(12)?;
    let vk_format = reader.u32_le()?;
    reader.skip(4)?;
    let width = reader.u32_le()?;
    let height = reader.u32_le()?.max(1);
    let depth = reader.u32_le()?;
    let arrays = reader.u32_le()?.max(1);
    let faces = reader.u32_le()?;
    let mips = reader.u32_le()?.max(1);
    let scheme = reader.u32_le()?;
    if scheme != 0 {
        return Err(reader.unsupported("supercompression"));
    }
    if depth > 1 {
        return Err(reader.unsupported("volume textures"));
    }
    if !matches!(faces, 1 | 6) {
        return Err(reader.malformed("face count"));
    }
    let resolved = from_vulkan(vk_format).ok_or(reader.unsupported("Vulkan format"))?;
    let layers = arrays
        .checked_mul(faces)
        .ok_or(reader.malformed("layer count"))?;
    if mips > 32 - width.max(height).leading_zeros().min(31) {
        return Err(reader.malformed("level count"));
    }
    check_shape(limits, &resolved, width, height, layers, mips)?;

    // The level index follows the 80-byte header: offset, length and
    // uncompressed length of each level, largest first.
    reader.seek(80)?;
    let mut levels = Vec::with_capacity(mips as usize);
    for _ in 0..mips {
        let offset = reader.u64_le()?;
        let length = reader.u64_le()?;
        reader.skip(8)?;
        levels.push((offset, length));
    }
    let mut by_level = Vec::with_capacity(mips as usize);
    for (level, (offset, length)) in levels.iter().enumerate() {
        let (w, h) = level_size(width, height, level as u32);
        let (Ok(offset), Ok(length)) = (usize::try_from(*offset), usize::try_from(*length)) else {
            return Err(reader.truncated());
        };
        let end = offset.checked_add(length).ok_or(reader.truncated())?;
        let mut level_reader = Reader::new(
            bytes.get(..end).ok_or(reader.truncated())?,
            FileFormat::Ktx2,
        );
        level_reader.seek(offset)?;
        let mut images = Vec::with_capacity(layers as usize);
        for _ in 0..layers {
            images.push(read_surface(&mut level_reader, &resolved, w, h)?);
        }
        by_level.push(images);
    }
    // Files are level-major; a texture is layer-major.
    let mut surfaces = Vec::with_capacity(layers as usize * mips as usize);
    for layer in 0..layers as usize {
        for level in &mut by_level {
            surfaces.push(std::mem::replace(
                &mut level[layer],
                Surface {
                    width: 0,
                    height: 0,
                    data: Vec::new(),
                },
            ));
        }
    }
    Ok(Texture {
        format: resolved.format,
        srgb: resolved.srgb,
        width,
        height,
        layers,
        cube: faces == 6,
        mip_levels: mips,
        surfaces,
    })
}

/// Encode a texture as DDS with the extended (DX10) header, which states
/// the exact format and whether it is sRGB.
///
/// # Errors
///
/// [`Error::SizeMismatch`] when the surface list does not match the
/// texture's shape, and [`Error::Unsupported`] for a cube whose layer count
/// is not a multiple of six.
pub fn encode_dds(texture: &Texture) -> Result<Vec<u8>, Error> {
    let unsupported = |what| Error::Unsupported {
        format: FileFormat::Dds,
        what,
    };
    if texture.layers == 0
        || texture.mip_levels == 0
        || texture.surfaces.len() != texture.layers as usize * texture.mip_levels as usize
    {
        return Err(Error::SizeMismatch);
    }
    if texture.cube && !texture.layers.is_multiple_of(6) {
        return Err(unsupported(
            "a cube map whose layer count is not a multiple of six",
        ));
    }
    for (index, surface) in texture.surfaces.iter().enumerate() {
        let level = (index % texture.mip_levels as usize) as u32;
        let (w, h) = level_size(texture.width, texture.height, level);
        let expected = texture.format.surface_bytes(w, h);
        if (surface.width, surface.height) != (w, h) || expected != Some(surface.data.len()) {
            return Err(Error::SizeMismatch);
        }
    }
    let srgb = texture.srgb;
    let dxgi: u32 = match texture.format {
        TextureFormat::Pixels(PixelFormat::R8) => 61,
        TextureFormat::Pixels(PixelFormat::Rg8) => 49,
        TextureFormat::Pixels(PixelFormat::Rgba8) => 28 + u32::from(srgb),
        TextureFormat::Pixels(PixelFormat::R16) => 56,
        TextureFormat::Pixels(PixelFormat::Rgba16) => 11,
        TextureFormat::Pixels(PixelFormat::Rgba32F) => 2,
        TextureFormat::Bc1 => 71 + u32::from(srgb),
        TextureFormat::Bc2 => 74 + u32::from(srgb),
        TextureFormat::Bc3 => 77 + u32::from(srgb),
        TextureFormat::Bc4 => 80,
        TextureFormat::Bc5 => 83,
        TextureFormat::Bc7 => 98 + u32::from(srgb),
    };
    let compressed = texture.format.block_bytes().is_some();
    let mipped = texture.mip_levels > 1;
    let first = texture
        .surfaces
        .first()
        .map_or(0, |surface| surface.data.len());
    let pitch = if compressed {
        first
    } else {
        first / texture.height.max(1) as usize
    };

    let mut words = [0u32; 31];
    words[0] = 124;
    words[1] =
        0x1007 | if mipped { 0x0002_0000 } else { 0 } | if compressed { 0x0008_0000 } else { 0x8 };
    words[2] = texture.height;
    words[3] = texture.width;
    words[4] = u32::try_from(pitch).unwrap_or(0);
    words[6] = texture.mip_levels;
    words[18] = 32;
    words[19] = 0x4;
    words[20] = u32::from_le_bytes(*b"DX10");
    words[26] = 0x1000 | if mipped { 0x0040_0008 } else { 0 } | if texture.cube { 0x8 } else { 0 };
    words[27] = if texture.cube { 0xFE00 } else { 0 };

    let mut out = b"DDS ".to_vec();
    for word in words {
        out.extend_from_slice(&word.to_le_bytes());
    }
    let arrays = if texture.cube {
        texture.layers / 6
    } else {
        texture.layers
    };
    for word in [dxgi, 3, if texture.cube { 4 } else { 0 }, arrays, 0] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for surface in &texture.surfaces {
        out.extend_from_slice(&surface.data);
    }
    Ok(out)
}
