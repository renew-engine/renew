//! Truevision TGA: every image type, with and without run-length
//! encoding, both ways.

use super::{FileFormat, Limits, Reader};
use crate::image::{try_capacity, try_filled};
use crate::{Error, Image, PixelFormat};

const FOOTER: &[u8; 18] = b"TRUEVISION-XFILE.\0";

/// The eighteen-byte header.
struct Header {
    id_length: usize,
    map_type: u8,
    kind: u8,
    map_first: usize,
    map_length: usize,
    map_bits: u8,
    width: u32,
    height: u32,
    bits: u8,
    descriptor: u8,
}

fn header(bytes: &[u8]) -> Option<Header> {
    let head = bytes.get(..18)?;
    let pair = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]);
    Some(Header {
        id_length: usize::from(head[0]),
        map_type: head[1],
        kind: head[2],
        map_first: usize::from(pair(3)),
        map_length: usize::from(pair(5)),
        map_bits: head[7],
        width: u32::from(pair(12)),
        height: u32::from(pair(14)),
        bits: head[16],
        descriptor: head[17],
    })
}

/// Whether the fields are a combination the format defines.
fn plausible(header: &Header) -> bool {
    let bits_fit = match header.kind {
        1 | 9 => header.bits == 8 && header.map_type == 1,
        2 | 10 => matches!(header.bits, 15 | 16 | 24 | 32),
        3 | 11 => matches!(header.bits, 8 | 16),
        _ => false,
    };
    let map_fits = match header.map_type {
        0 => true,
        1 => matches!(header.map_bits, 15 | 16 | 24 | 32),
        _ => false,
    };
    bits_fit && map_fits && header.width > 0 && header.height > 0 && header.descriptor & 0xC0 == 0
}

/// Whether `bytes` could be a TGA: a version-2 footer, or a header that
/// holds together.
pub(crate) fn looks_like(bytes: &[u8]) -> bool {
    if bytes.len() >= 18 + FOOTER.len() && bytes.ends_with(FOOTER) {
        return true;
    }
    let Some(header) = header(bytes) else {
        return false;
    };
    plausible(&header)
}

// Header, colour map, packets, then pixels: one file read top to bottom.
#[allow(clippy::too_many_lines)]
pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Tga);
    let Some(header) = header(bytes) else {
        return Err(reader.truncated());
    };
    if matches!(header.kind, 32 | 33) {
        return Err(reader.unsupported("Huffman-compressed image types 32 and 33"));
    }
    if !plausible(&header) {
        return Err(reader.malformed("header fields"));
    }
    let (width, height) = (header.width, header.height);
    let mapped = matches!(header.kind, 1 | 9);
    let grey = matches!(header.kind, 3 | 11);
    let format = match (grey, header.bits) {
        (true, 8) => PixelFormat::R8,
        (true, _) => PixelFormat::Rg8,
        _ => PixelFormat::Rgba8,
    };
    let out_size = format.bytes_per_pixel();
    let out_len = limits.check(width, height, format)?;

    reader.seek(18)?;
    reader.skip(header.id_length)?;
    let entry_bytes = usize::from(header.map_bits).div_ceil(8);
    let map = if header.map_type == 1 {
        reader.bytes(header.map_length * entry_bytes)?
    } else {
        &[]
    };

    // Unpack to one source pixel after another, in file order.
    let pixel_bytes = usize::from(header.bits).div_ceil(8);
    let count = width as usize * height as usize;
    // A run-length packet names at most 128 pixels.
    reader.require(if header.kind >= 9 {
        count.div_ceil(128) * (1 + pixel_bytes)
    } else {
        count * pixel_bytes
    })?;
    let mut source = try_capacity(count * pixel_bytes, width, height)?;
    if header.kind >= 9 {
        while source.len() < count * pixel_bytes {
            let packet = reader.u8()?;
            let run = usize::from(packet & 0x7F) + 1;
            if packet & 0x80 != 0 {
                let pixel = reader.bytes(pixel_bytes)?;
                for _ in 0..run {
                    source.extend_from_slice(pixel);
                }
            } else {
                source.extend_from_slice(reader.bytes(run * pixel_bytes)?);
            }
        }
        source.truncate(count * pixel_bytes);
    } else {
        source.extend_from_slice(reader.bytes(count * pixel_bytes)?);
    }

    let alpha_bits = header.descriptor & 0x0F;
    let colour = |bytes: &[u8], bits: u8| -> [u8; 4] {
        match bits {
            15 | 16 => {
                let value = u16::from_le_bytes([bytes[0], bytes[1]]);
                let five = |v: u16| {
                    let v = (v & 31) as u8;
                    (v << 3) | (v >> 2)
                };
                let alpha = if bits == 16 && alpha_bits > 0 && value & 0x8000 == 0 {
                    0
                } else {
                    255
                };
                [five(value >> 10), five(value >> 5), five(value), alpha]
            }
            24 => [bytes[2], bytes[1], bytes[0], 255],
            _ => [bytes[2], bytes[1], bytes[0], bytes[3]],
        }
    };

    let mut data = try_filled(out_len, 0u8, width, height)?;
    let top_down = header.descriptor & 0x20 != 0;
    let right_to_left = header.descriptor & 0x10 != 0;
    let (wide, tall) = (width as usize, height as usize);
    for (index, pixel) in source.chunks_exact(pixel_bytes).enumerate() {
        let (mut x, mut y) = (index % wide, index / wide);
        if !top_down {
            y = tall - 1 - y;
        }
        if right_to_left {
            x = wide - 1 - x;
        }
        let target = &mut data[(y * wide + x) * out_size..][..out_size];
        if grey {
            target.copy_from_slice(&pixel[..out_size]);
        } else if mapped {
            let entry = usize::from(pixel[0])
                .checked_sub(header.map_first)
                .and_then(|entry| map.get(entry * entry_bytes..(entry + 1) * entry_bytes))
                .ok_or(reader.malformed("colour-map index past the map"))?;
            target.copy_from_slice(&colour(entry, header.map_bits));
        } else {
            target.copy_from_slice(&colour(pixel, header.bits));
        }
    }
    // Many writers leave the attribute-bit count at zero and the alpha
    // bytes too; an image that is transparent everywhere is that, not art.
    let has_alpha = if mapped { header.map_bits } else { header.bits } == 32;
    if format == PixelFormat::Rgba8 && has_alpha && data.chunks_exact(4).all(|p| p[3] == 0) {
        for pixel in data.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Image::from_raw(width, height, format, true, data)
}

/// Encode as TGA, top row first, with a version-2 footer.
///
/// One-channel images are written as 8-bit greyscale, two-channel ones as
/// 16-bit grey with alpha, and four-channel 8-bit ones as 24-bit when every
/// pixel is opaque, else 32-bit. `rle` run-length encodes each row.
///
/// # Errors
///
/// [`Error::PixelFormat`] for 16-bit and float images, and
/// [`Error::TooLarge`] past 65535 pixels a side.
pub fn encode_tga(image: &Image, rle: bool) -> Result<Vec<u8>, Error> {
    let (width, height) = (image.width(), image.height());
    let (Ok(short_width), Ok(short_height)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(Error::TooLarge { width, height });
    };
    let data = image.data();
    let (kind, bits, descriptor, pixels): (u8, u8, u8, Vec<u8>) = match image.format() {
        PixelFormat::R8 => (3, 8, 0x20, data.to_vec()),
        PixelFormat::Rg8 => (3, 16, 0x28, data.to_vec()),
        PixelFormat::Rgba8 => {
            if data.chunks_exact(4).all(|pixel| pixel[3] == 255) {
                let bgr = data
                    .chunks_exact(4)
                    .flat_map(|p| [p[2], p[1], p[0]])
                    .collect();
                (2, 24, 0x20, bgr)
            } else {
                let bgra = data
                    .chunks_exact(4)
                    .flat_map(|p| [p[2], p[1], p[0], p[3]])
                    .collect();
                (2, 32, 0x28, bgra)
            }
        }
        format => {
            return Err(Error::PixelFormat {
                format,
                operation: "TGA encoding",
            });
        }
    };
    let size = usize::from(bits / 8);
    let mut out = vec![0u8; 18];
    out[2] = if rle { kind + 8 } else { kind };
    out[12..14].copy_from_slice(&short_width.to_le_bytes());
    out[14..16].copy_from_slice(&short_height.to_le_bytes());
    out[16] = bits;
    out[17] = descriptor;
    if rle {
        for row in pixels.chunks_exact(width as usize * size) {
            let cells: Vec<&[u8]> = row.chunks_exact(size).collect();
            let mut at = 0;
            while at < cells.len() {
                let mut run = 1;
                while at + run < cells.len() && run < 128 && cells[at + run] == cells[at] {
                    run += 1;
                }
                if run >= 2 {
                    out.push(0x80 | (run - 1) as u8);
                    out.extend_from_slice(cells[at]);
                    at += run;
                    continue;
                }
                // A literal stretch runs until two equal neighbours.
                let mut span = 1;
                while at + span < cells.len()
                    && span < 128
                    && !(at + span + 1 < cells.len() && cells[at + span] == cells[at + span + 1])
                {
                    span += 1;
                }
                out.push((span - 1) as u8);
                for cell in &cells[at..at + span] {
                    out.extend_from_slice(cell);
                }
                at += span;
            }
        }
    } else {
        out.extend_from_slice(&pixels);
    }
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(FOOTER);
    Ok(out)
}
