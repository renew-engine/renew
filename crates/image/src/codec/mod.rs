//! File formats: sniffing, decoding and encoding.

pub(crate) mod bmp;
pub(crate) mod exr;
pub(crate) mod hdr;
pub(crate) mod qoi;
pub(crate) mod tga;
mod vp8;
mod vp8_tables;
mod vp8l;
pub(crate) mod webp;

use crate::image::{byte_len, try_capacity};
use crate::{Error, Image, PixelFormat};

/// A file format this crate recognises.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileFormat {
    /// Portable Network Graphics.
    Png,
    /// JPEG (JFIF or Exif).
    Jpeg,
    /// Truevision TGA.
    Tga,
    /// Windows bitmap.
    Bmp,
    /// Radiance RGBE (`.hdr`).
    Hdr,
    /// Quite OK Image.
    Qoi,
    /// `DirectDraw` Surface.
    Dds,
    /// Khronos Texture 2.
    Ktx2,
    /// WebP, lossy or lossless.
    WebP,
    /// `OpenEXR`.
    Exr,
}

/// Caps applied before a decoder allocates.
///
/// Every decoder checks the header against these before it allocates for
/// pixels, and sizes nothing from a count the file is too short to hold —
/// except where the format itself can name many pixels in a few bytes (an
/// end-of-bitmap code in run-length BMP, a run-length or deflate stream in
/// HDR and `OpenEXR`), which allocate the one picture-sized buffer the
/// limits allow once the file holds at least the shortest data that could
/// produce it. Working memory peaks at about twice `max_bytes` (PNG: the
/// decompressed stream beside the picture; TGA, JPEG colour and RGB PNG:
/// the file's layout beside the returned one; JPEG: its coefficients),
/// plus the file. An allocation the system refuses is
/// [`Error::TooLarge`], not an abort. Decoding time is bounded by the
/// limits too: JPEG by [`Limits::max_passes`], `OpenEXR` by counting every
/// stored channel against `max_bytes`, and every other format by work
/// linear in the picture and the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The widest image accepted, in pixels.
    pub max_width: u32,
    /// The tallest image accepted, in pixels.
    pub max_height: u32,
    /// The most bytes one decoded image (or one texture, all levels
    /// together) may occupy, in the format it is returned in. For `OpenEXR`
    /// the samples stored in the file, every channel counted, are held to
    /// it as well.
    pub max_bytes: usize,
    /// The JPEG work budget, in passes over the frame: forwarded to
    /// [`renew_jpeg::Limits::max_passes`], which says how a scan is
    /// charged. Scans past it are not decoded and the result is flagged
    /// [`Decoded::damaged`]. Ignored by every other format.
    pub max_passes: u32,
}

impl Default for Limits {
    /// 16384 × 16384 pixels, 1 GiB and `renew_jpeg`'s default work budget
    /// (16 passes).
    fn default() -> Self {
        Self {
            max_width: 16384,
            max_height: 16384,
            max_bytes: 1 << 30,
            max_passes: renew_jpeg::Limits::default().max_passes,
        }
    }
}

impl Limits {
    /// The byte length of a `width` × `height` image of `format`, or the
    /// refusal that names why it may not be allocated.
    pub(crate) fn check(
        &self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<usize, Error> {
        let bytes = byte_len(width, height, format)?;
        if width > self.max_width || height > self.max_height || bytes > self.max_bytes {
            return Err(Error::TooLarge { width, height });
        }
        Ok(bytes)
    }
}

/// How to decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Dimension and memory caps.
    pub limits: Limits,
    /// Rotate or mirror the picture upright when the file carries an Exif
    /// orientation.
    pub apply_orientation: bool,
}

/// A decoded file: the image and what else the file said.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// The pixels.
    pub image: Image,
    /// Which format the bytes were in.
    pub format: FileFormat,
    /// The Exif orientation the file carried, 1 to 8. When
    /// [`DecodeOptions::apply_orientation`] was set the image has already
    /// been turned upright.
    pub orientation: Option<u8>,
    /// Pixel density in pixels per metre, horizontal then vertical, when
    /// the file states one in physical units (JPEG, BMP, PNG `pHYs`).
    pub density: Option<(f32, f32)>,
    /// The file ended early; part of the picture is missing or coarse.
    /// Only JPEG decodes past truncation — every other format refuses.
    pub truncated: bool,
    /// The file's compressed data was corrupt in places; part of the
    /// picture is wrong. JPEG only.
    pub damaged: bool,
}

/// Which format `bytes` are in, judged from their content alone.
///
/// TGA has no signature, so it is recognised last: by its version-2 footer,
/// or by a header whose every field is plausible.
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<FileFormat> {
    const KTX2: [u8; 12] = [
        0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ];
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(FileFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(FileFormat::Jpeg)
    } else if bytes.starts_with(b"qoif") {
        Some(FileFormat::Qoi)
    } else if bytes.starts_with(b"DDS ") {
        Some(FileFormat::Dds)
    } else if bytes.starts_with(&KTX2) {
        Some(FileFormat::Ktx2)
    } else if bytes.starts_with(b"#?") {
        Some(FileFormat::Hdr)
    } else if bytes.starts_with(b"BM")
        && matches!(bytes.get(14), Some(12 | 40 | 52 | 56 | 64 | 108 | 124))
    {
        Some(FileFormat::Bmp)
    } else if exr::looks_like(bytes) {
        Some(FileFormat::Exr)
    } else if webp::looks_like(bytes) {
        Some(FileFormat::WebP)
    } else if tga::looks_like(bytes) {
        Some(FileFormat::Tga)
    } else {
        None
    }
}

/// Decode an image file of any supported format with the default options.
///
/// A DDS or KTX2 file yields its first, largest surface; block-compressed
/// BC1 to BC5 data is decompressed. Use [`crate::texture::decode_texture`]
/// to keep the mip levels and the blocks.
///
/// # Errors
///
/// [`Error::UnknownFormat`] when the content matches nothing, otherwise
/// whatever the format's decoder reports.
pub fn decode(bytes: &[u8]) -> Result<Image, Error> {
    decode_with(bytes, &DecodeOptions::default()).map(|decoded| decoded.image)
}

/// Decode an image file of any supported format.
///
/// # Errors
///
/// As [`decode`], plus [`Error::TooLarge`] for an image past the limits.
pub fn decode_with(bytes: &[u8], options: &DecodeOptions) -> Result<Decoded, Error> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    let limits = &options.limits;
    let mut decoded = Decoded {
        image: Image::from_parts(1, 1, PixelFormat::R8, false, vec![0]),
        format,
        orientation: None,
        density: None,
        truncated: false,
        damaged: false,
    };
    match format {
        FileFormat::Png => {
            let (image, density) = decode_png(bytes, limits)?;
            decoded.image = image;
            decoded.density = density;
        }
        FileFormat::Jpeg => decode_jpeg(bytes, limits, &mut decoded)?,
        FileFormat::Tga => decoded.image = tga::decode(bytes, limits)?,
        FileFormat::Bmp => {
            let (image, density) = bmp::decode(bytes, limits)?;
            decoded.image = image;
            decoded.density = density;
        }
        FileFormat::Hdr => decoded.image = hdr::decode(bytes, limits)?,
        FileFormat::Qoi => decoded.image = qoi::decode(bytes, limits)?,
        FileFormat::WebP => decoded.image = webp::decode(bytes, limits)?,
        FileFormat::Exr => decoded.image = exr::decode(bytes, limits)?,
        FileFormat::Dds | FileFormat::Ktx2 => {
            decoded.image = crate::texture::decode_texture_with(bytes, limits)?.to_image()?;
        }
    }
    if let (true, Some(orientation)) = (options.apply_orientation, decoded.orientation) {
        decoded.image = crate::ops::orient(&decoded.image, orientation);
    }
    Ok(decoded)
}

/// The format a PNG of `layout` is returned in.
const fn png_format(layout: renew_png::read::Layout) -> PixelFormat {
    use renew_png::read::Layout;
    match layout {
        Layout::Grey8 => PixelFormat::R8,
        Layout::GreyAlpha8 => PixelFormat::Rg8,
        Layout::Rgb8 | Layout::Rgba8 => PixelFormat::Rgba8,
        Layout::Grey16 => PixelFormat::R16,
        Layout::Rgb16 | Layout::GreyAlpha16 | Layout::Rgba16 => PixelFormat::Rgba16,
    }
}

fn decode_png(bytes: &[u8], limits: &Limits) -> Result<(Image, Option<(f32, f32)>), Error> {
    use renew_png::read::Layout;
    // The header chunks say the size and the layout; refuse an image whose
    // result would be past the limits before anything is decompressed.
    let probe = renew_png::read::probe(bytes)?;
    limits.check(probe.width, probe.height, png_format(probe.layout))?;
    let picture = renew_png::read::read_with(
        bytes,
        &renew_png::read::Limits {
            max_width: limits.max_width,
            max_height: limits.max_height,
            max_bytes: limits.max_bytes,
        },
    )?;
    let (width, height) = (picture.width, picture.height);
    // Only a density in metres says how large a pixel is.
    let density = picture
        .pixel_density
        .filter(|(x, y, unit)| *unit == 1 && *x > 0 && *y > 0)
        .map(|(x, y, _)| (x as f32, y as f32));
    // Samples are sRGB-encoded unless the file says its gamma is one.
    let srgb = picture.srgb_intent.is_some() || picture.gamma != Some(100_000);
    let (format, data) = match picture.layout {
        Layout::Grey8 => (PixelFormat::R8, picture.data),
        Layout::GreyAlpha8 => (PixelFormat::Rg8, picture.data),
        Layout::Rgba8 => (PixelFormat::Rgba8, picture.data),
        Layout::Grey16 => (PixelFormat::R16, picture.data),
        Layout::Rgba16 => (PixelFormat::Rgba16, picture.data),
        Layout::Rgb8 => {
            limits.check(width, height, PixelFormat::Rgba8)?;
            let mut data = try_capacity(picture.data.len() / 3 * 4, width, height)?;
            for pixel in picture.data.chunks_exact(3) {
                data.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
            (PixelFormat::Rgba8, data)
        }
        Layout::Rgb16 => {
            limits.check(width, height, PixelFormat::Rgba16)?;
            let mut data = try_capacity(picture.data.len() / 6 * 8, width, height)?;
            for pixel in picture.data.chunks_exact(6) {
                data.extend_from_slice(pixel);
                data.extend_from_slice(&[255, 255]);
            }
            (PixelFormat::Rgba16, data)
        }
        Layout::GreyAlpha16 => {
            limits.check(width, height, PixelFormat::Rgba16)?;
            let mut data = try_capacity(picture.data.len() * 2, width, height)?;
            for pixel in picture.data.chunks_exact(4) {
                let grey = [pixel[0], pixel[1]];
                data.extend_from_slice(&grey);
                data.extend_from_slice(&grey);
                data.extend_from_slice(&grey);
                data.extend_from_slice(&pixel[2..]);
            }
            (PixelFormat::Rgba16, data)
        }
    };
    limits.check(width, height, format)?;
    Ok((Image::from_raw(width, height, format, srgb, data)?, density))
}

fn decode_jpeg(bytes: &[u8], limits: &Limits, decoded: &mut Decoded) -> Result<(), Error> {
    let options = renew_jpeg::Options {
        limits: renew_jpeg::Limits {
            max_width: limits.max_width,
            max_height: limits.max_height,
            max_bytes: limits.max_bytes,
            max_passes: limits.max_passes,
        },
        strict: false,
    };
    let jpeg = renew_jpeg::decode_with(bytes, &options)?;
    let (width, height) = (jpeg.info.width, jpeg.info.height);
    decoded.image = match jpeg.layout {
        renew_jpeg::Layout::Gray16 => {
            Image::from_raw(width, height, PixelFormat::R16, true, jpeg.pixels)?
        }
        renew_jpeg::Layout::Rgb16 => {
            limits.check(width, height, PixelFormat::Rgba16)?;
            let mut data = try_capacity(jpeg.pixels.len() / 6 * 8, width, height)?;
            for pixel in jpeg.pixels.chunks_exact(6) {
                data.extend_from_slice(pixel);
                data.extend_from_slice(&[255, 255]);
            }
            Image::from_raw(width, height, PixelFormat::Rgba16, true, data)?
        }
        renew_jpeg::Layout::Gray8 => {
            Image::from_raw(width, height, PixelFormat::R8, true, jpeg.pixels)?
        }
        renew_jpeg::Layout::Rgb8 => {
            limits.check(width, height, PixelFormat::Rgba8)?;
            let mut data = try_capacity(jpeg.pixels.len() / 3 * 4, width, height)?;
            for pixel in jpeg.pixels.chunks_exact(3) {
                data.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
            Image::from_raw(width, height, PixelFormat::Rgba8, true, data)?
        }
    };
    decoded.orientation = jpeg.info.orientation;
    decoded.density = jpeg.info.density.and_then(|density| {
        let per_metre = match density.unit {
            renew_jpeg::DensityUnit::PerInch => 1.0 / 0.0254,
            renew_jpeg::DensityUnit::PerCentimetre => 100.0,
            renew_jpeg::DensityUnit::Aspect => return None,
        };
        Some((density.x * per_metre, density.y * per_metre))
    });
    decoded.truncated = jpeg.truncated;
    decoded.damaged = jpeg.damaged;
    Ok(())
}

/// Encode as PNG. One-channel images are written as greyscale, two-channel
/// ones as grey with alpha, and four-channel ones as RGB when every pixel
/// is opaque, else RGBA; 16-bit formats stay 16-bit. The sRGB flag becomes
/// an `sRGB` chunk, or a `gAMA` of one for linear data.
///
/// # Errors
///
/// [`Error::PixelFormat`] for a float image (write those as HDR), or
/// [`Error::PngEncode`].
pub fn encode_png(image: &Image) -> Result<Vec<u8>, Error> {
    use renew_png::read::Layout;
    let data = image.data();
    let stripped;
    let (layout, data) = match image.format() {
        PixelFormat::R8 => (Layout::Grey8, data),
        PixelFormat::Rg8 => (Layout::GreyAlpha8, data),
        PixelFormat::R16 => (Layout::Grey16, data),
        PixelFormat::Rgba8 => {
            if data.chunks_exact(4).all(|pixel| pixel[3] == 255) {
                stripped = data
                    .chunks_exact(4)
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect::<Vec<u8>>();
                (Layout::Rgb8, stripped.as_slice())
            } else {
                (Layout::Rgba8, data)
            }
        }
        PixelFormat::Rgba16 => {
            if data
                .chunks_exact(8)
                .all(|pixel| pixel[6] == 255 && pixel[7] == 255)
            {
                stripped = data
                    .chunks_exact(8)
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], pixel[3], pixel[4], pixel[5]])
                    .collect::<Vec<u8>>();
                (Layout::Rgb16, stripped.as_slice())
            } else {
                (Layout::Rgba16, data)
            }
        }
        PixelFormat::Rgba32F => {
            return Err(Error::PixelFormat {
                format: image.format(),
                operation: "PNG encoding",
            });
        }
    };
    let options = if image.is_srgb() {
        renew_png::write::WriteOptions {
            gamma: Some(45455),
            srgb_intent: Some(0),
            filter: true,
        }
    } else {
        renew_png::write::WriteOptions {
            gamma: Some(100_000),
            srgb_intent: None,
            filter: true,
        }
    };
    Ok(renew_png::write::write(
        image.width(),
        image.height(),
        layout,
        data,
        &options,
    )?)
}

/// A bounds-checked cursor over a file's bytes.
pub(crate) struct Reader<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) pos: usize,
    format: FileFormat,
}

impl<'a> Reader<'a> {
    pub(crate) const fn new(data: &'a [u8], format: FileFormat) -> Self {
        Self {
            data,
            pos: 0,
            format,
        }
    }

    pub(crate) const fn truncated(&self) -> Error {
        Error::Truncated {
            format: self.format,
            at: self.data.len(),
        }
    }

    pub(crate) const fn malformed(&self, what: &'static str) -> Error {
        Error::Malformed {
            format: self.format,
            what,
        }
    }

    pub(crate) const fn unsupported(&self, what: &'static str) -> Error {
        Error::Unsupported {
            format: self.format,
            what,
        }
    }

    pub(crate) fn bytes(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(count).ok_or(self.truncated())?;
        let slice = self.data.get(self.pos..end).ok_or(self.truncated())?;
        self.pos = end;
        Ok(slice)
    }

    /// Bytes left after the cursor.
    pub(crate) const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Refuse a file that cannot hold `needed` more bytes, before anything
    /// is allocated on its say-so.
    pub(crate) fn require(&self, needed: usize) -> Result<(), Error> {
        if self.remaining() < needed {
            return Err(self.truncated());
        }
        Ok(())
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<(), Error> {
        self.bytes(count).map(|_| ())
    }

    pub(crate) fn seek(&mut self, pos: usize) -> Result<(), Error> {
        if pos > self.data.len() {
            return Err(self.truncated());
        }
        self.pos = pos;
        Ok(())
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.bytes(1)?[0])
    }

    pub(crate) fn u16_le(&mut self) -> Result<u16, Error> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub(crate) fn u32_le(&mut self) -> Result<u32, Error> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(crate) fn i32_le(&mut self) -> Result<i32, Error> {
        Ok(self.u32_le()? as i32)
    }

    pub(crate) fn u64_le(&mut self) -> Result<u64, Error> {
        let low = u64::from(self.u32_le()?);
        let high = u64::from(self.u32_le()?);
        Ok(low | (high << 32))
    }

    pub(crate) fn u32_be(&mut self) -> Result<u32, Error> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

/// Scale a value of `bits` bits (1..=16) to eight.
pub(crate) fn scale_to_8(value: u32, bits: u32) -> u8 {
    match bits {
        0 => 0,
        8 => value as u8,
        1..=7 => (value * 255 / ((1 << bits) - 1)) as u8,
        _ => (value >> (bits - 8)) as u8,
    }
}
