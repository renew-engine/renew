//! Windows bitmaps: palettes at 1, 4 and 8 bits (RLE included), 16-bit
//! and 32-bit with bit masks, 24-bit, bottom-up and top-down.

use super::{FileFormat, Limits, Reader, scale_to_8};
use crate::image::try_filled;
use crate::{Error, Image, PixelFormat};

/// Where a channel sits in a pixel value.
#[derive(Clone, Copy)]
struct Mask {
    shift: u32,
    bits: u32,
}

impl Mask {
    fn new(mask: u32) -> Self {
        if mask == 0 {
            return Self { shift: 0, bits: 0 };
        }
        let shift = mask.trailing_zeros();
        Self {
            shift,
            bits: (mask >> shift).trailing_ones(),
        }
    }

    fn get(self, value: u32) -> u8 {
        if self.bits == 0 {
            return 0;
        }
        let field = (value >> self.shift) & (u32::MAX >> (32 - self.bits));
        scale_to_8(field, self.bits)
    }
}

/// Decode a BMP to RGBA8, with its density in pixels per metre.
#[allow(clippy::too_many_lines)]
pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<(Image, Option<(f32, f32)>), Error> {
    let mut reader = Reader::new(bytes, FileFormat::Bmp);
    if reader.bytes(2)? != b"BM" {
        return Err(reader.malformed("signature"));
    }
    reader.skip(8)?;
    let data_offset = reader.u32_le()? as usize;
    let header_size = reader.u32_le()? as usize;
    let (width, raw_height, bits, compression, mut used, density);
    let mut masks = [0u32; 4];
    if header_size == 12 {
        width = i32::from(reader.u16_le()?);
        raw_height = i32::from(reader.u16_le()?);
        reader.skip(2)?;
        bits = reader.u16_le()?;
        compression = 0;
        used = 0;
        density = None;
    } else if matches!(header_size, 40 | 52 | 56 | 108 | 124) {
        width = reader.i32_le()?;
        raw_height = reader.i32_le()?;
        reader.skip(2)?;
        bits = reader.u16_le()?;
        compression = reader.u32_le()?;
        reader.skip(4)?;
        let (x_density, y_density) = (reader.i32_le()?, reader.i32_le()?);
        density = (x_density > 0 && y_density > 0).then_some((x_density as f32, y_density as f32));
        used = reader.u32_le()? as usize;
        reader.skip(4)?;
        // Masks are part of the larger headers, and trail the 40-byte one
        // when the compression field asks for them.
        let mask_count = match (header_size, compression) {
            (40, 3) | (52, _) => 3,
            (40, 6) | (56.., _) => 4,
            _ => 0,
        };
        for mask in masks.iter_mut().take(mask_count) {
            *mask = reader.u32_le()?;
        }
        if header_size > 40 {
            reader.seek(14 + header_size)?;
        }
    } else {
        return Err(reader.unsupported("header size"));
    }
    if width <= 0 || raw_height == 0 || raw_height == i32::MIN {
        return Err(reader.malformed("width or height"));
    }
    let top_down = raw_height < 0;
    let (width, height) = (width.unsigned_abs(), raw_height.unsigned_abs());
    if !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(reader.malformed("bit count"));
    }
    match (compression, bits) {
        (0, _) | (1, 8) | (2, 4) | (3 | 6, 16 | 32) => {}
        (4 | 5, _) => return Err(reader.unsupported("embedded JPEG or PNG data")),
        _ => return Err(reader.malformed("compression does not fit the bit count")),
    }
    let out_len = limits.check(width, height, PixelFormat::Rgba8)?;
    let (wide, tall) = (width as usize, height as usize);

    let mut palette: Vec<[u8; 4]> = Vec::new();
    if bits <= 8 {
        if used == 0 || used > 1 << bits {
            used = 1 << bits;
        }
        let entry = if header_size == 12 { 3 } else { 4 };
        for _ in 0..used {
            // A palette cut short by the pixel data is tolerated: writers
            // disagree about how many entries they promise.
            if data_offset != 0 && reader.pos + entry > data_offset {
                break;
            }
            let colour = reader.bytes(entry)?;
            palette.push([colour[2], colour[1], colour[0], 255]);
        }
    }
    if data_offset != 0 {
        reader.seek(data_offset)?;
    }

    if compression == 1 || compression == 2 {
        // The format defines run-length rows bottom-up only.
        if top_down {
            return Err(reader.malformed("top-down run-length bitmap"));
        }
        // A run-length stream can name a whole picture in a few bytes (an
        // end-of-bitmap code leaves the rest at index zero), so this is the
        // one allocation, within the limits, straight in its final layout.
        let background = *palette
            .first()
            .ok_or(reader.malformed("palette index past the palette"))?;
        let mut data = try_filled(out_len, 0u8, width, height)?;
        for pixel in data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&background);
        }
        unpack_rle(
            &mut reader,
            &palette,
            wide,
            tall,
            compression == 2,
            &mut data,
        )?;
        return Ok((
            Image::from_raw(width, height, PixelFormat::Rgba8, true, data)?,
            density,
        ));
    }

    if compression == 0 {
        masks = match bits {
            16 => [0x7C00, 0x03E0, 0x001F, 0],
            _ => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0],
        };
    }
    let [red, green, blue, alpha] = masks.map(Mask::new);
    let stride = (wide * usize::from(bits)).div_ceil(32) * 4;
    reader.require(stride * tall)?;
    let mut data = try_filled(out_len, 0u8, width, height)?;
    let mut any_alpha = false;
    for row in 0..tall {
        let line = reader.bytes(stride)?;
        let y = if top_down { row } else { tall - 1 - row };
        let out = &mut data[y * wide * 4..(y + 1) * wide * 4];
        for (x, pixel) in out.chunks_exact_mut(4).enumerate() {
            match bits {
                1 | 4 | 8 => {
                    let depth = usize::from(bits);
                    let bit = x * depth;
                    let index =
                        (line[bit / 8] >> (8 - depth - bit % 8)) & ((1u16 << depth) - 1) as u8;
                    let colour = palette
                        .get(usize::from(index))
                        .ok_or(reader.malformed("palette index past the palette"))?;
                    pixel.copy_from_slice(colour);
                }
                24 => pixel.copy_from_slice(&[line[x * 3 + 2], line[x * 3 + 1], line[x * 3], 255]),
                _ => {
                    let value = if bits == 16 {
                        u32::from(u16::from_le_bytes([line[x * 2], line[x * 2 + 1]]))
                    } else {
                        u32::from_le_bytes([
                            line[x * 4],
                            line[x * 4 + 1],
                            line[x * 4 + 2],
                            line[x * 4 + 3],
                        ])
                    };
                    let opacity = if alpha.bits > 0 {
                        alpha.get(value)
                    } else if bits == 32 && compression == 0 {
                        // No mask says the fourth byte is alpha, but many
                        // tools store it there; decided once every pixel
                        // has been seen.
                        (value >> 24) as u8
                    } else {
                        255
                    };
                    any_alpha |= opacity != 0;
                    pixel.copy_from_slice(&[
                        red.get(value),
                        green.get(value),
                        blue.get(value),
                        opacity,
                    ]);
                }
            }
        }
    }
    if bits == 32 && compression == 0 && !any_alpha {
        for pixel in data.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Ok((
        Image::from_raw(width, height, PixelFormat::Rgba8, true, data)?,
        density,
    ))
}

/// RLE8 or RLE4 into `out`, top-down RGBA8, from file rows that run
/// bottom-up. Pixels the stream never names keep what `out` holds. The
/// stream must end with an end-of-bitmap code or reach past the last row;
/// one that simply stops is [`Error::Truncated`].
fn unpack_rle(
    reader: &mut Reader<'_>,
    palette: &[[u8; 4]],
    width: usize,
    height: usize,
    nibbles: bool,
    out: &mut [u8],
) -> Result<(), Error> {
    let bad_index = reader.malformed("palette index past the palette");
    let (mut x, mut y) = (0usize, 0usize);
    let mut put = |x: &mut usize, y: usize, value: u8| -> Result<(), Error> {
        if *x < width && y < height {
            let colour = palette.get(usize::from(value)).ok_or(bad_index)?;
            let at = ((height - 1 - y) * width + *x) * 4;
            if let Some(pixel) = out.get_mut(at..at + 4) {
                pixel.copy_from_slice(colour);
            }
        }
        *x += 1;
        Ok(())
    };
    while y < height {
        let count = reader.u8()?;
        let value = reader.u8()?;
        if count > 0 {
            for step in 0..usize::from(count) {
                let index = match (nibbles, step % 2) {
                    (false, _) => value,
                    (true, 0) => value >> 4,
                    (true, _) => value & 15,
                };
                put(&mut x, y, index)?;
            }
            continue;
        }
        match value {
            0 => {
                x = 0;
                y += 1;
            }
            1 => break,
            2 => {
                x += usize::from(reader.u8()?);
                y += usize::from(reader.u8()?);
            }
            literal => {
                let literal = usize::from(literal);
                let byte_count = if nibbles {
                    literal.div_ceil(2)
                } else {
                    literal
                };
                let bytes = reader.bytes(byte_count)?;
                for step in 0..literal {
                    let index = match (nibbles, step % 2) {
                        (false, _) => bytes[step],
                        (true, 0) => bytes[step / 2] >> 4,
                        (true, _) => bytes[step / 2] & 15,
                    };
                    put(&mut x, y, index)?;
                }
                // Literal runs are padded to a 16-bit boundary.
                if byte_count % 2 == 1 {
                    reader.skip(1)?;
                }
            }
        }
    }
    Ok(())
}

/// Encode as BMP, bottom-up as the format prefers.
///
/// One-channel images are written with a 256-grey palette; four-channel
/// 8-bit images as 24-bit when every pixel is opaque, else as 32-bit with
/// an alpha mask in a version-5 header.
///
/// # Errors
///
/// [`Error::PixelFormat`] for two-channel, 16-bit and float images, and
/// [`Error::TooLarge`] when the file would pass 4 GiB.
pub fn encode_bmp(image: &Image) -> Result<Vec<u8>, Error> {
    let (width, height) = (image.width(), image.height());
    let too_large = Error::TooLarge { width, height };
    let data = image.data();
    let (bits, header_size, palette_size): (u16, u32, u32) = match image.format() {
        PixelFormat::R8 => (8, 40, 1024),
        PixelFormat::Rgba8 if data.chunks_exact(4).all(|pixel| pixel[3] == 255) => (24, 40, 0),
        PixelFormat::Rgba8 => (32, 124, 0),
        format => {
            return Err(Error::PixelFormat {
                format,
                operation: "BMP encoding",
            });
        }
    };
    let stride = (width as usize * usize::from(bits)).div_ceil(32) * 4;
    let pixel_bytes = stride.checked_mul(height as usize).ok_or(too_large)?;
    let offset = 14 + header_size + palette_size;
    let total = u32::try_from(pixel_bytes)
        .ok()
        .and_then(|bytes| bytes.checked_add(offset))
        .ok_or(too_large)?;
    let (Ok(signed_width), Ok(signed_height)) = (i32::try_from(width), i32::try_from(height))
    else {
        return Err(too_large);
    };

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    out.extend_from_slice(&signed_width.to_le_bytes());
    out.extend_from_slice(&signed_height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&(if bits == 32 { 3u32 } else { 0 }).to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    // 72 dots per inch, the conventional default.
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    if bits == 32 {
        for mask in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000] {
            out.extend_from_slice(&mask.to_le_bytes());
        }
        out.extend_from_slice(b"BGRs");
        out.extend_from_slice(&[0; 48]);
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&[0; 12]);
    }
    if bits == 8 {
        for grey in 0..=255u8 {
            out.extend_from_slice(&[grey, grey, grey, 0]);
        }
    }
    let size = image.format().bytes_per_pixel();
    for row in data.chunks_exact(width as usize * size).rev() {
        let start = out.len();
        match bits {
            8 => out.extend_from_slice(row),
            24 => out.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]])),
            _ => out.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]])),
        }
        out.resize(start + stride, 0);
    }
    Ok(out)
}
