//! `OpenEXR`: single-part scanline images, uncompressed, run-length or ZIP
//! compressed, with half, float and unsigned-integer channels.

use super::{FileFormat, Limits, Reader};
use crate::image::try_filled;
use crate::texture::half_to_f32;
use crate::{Error, Image, PixelFormat};

const MAGIC: [u8; 4] = [0x76, 0x2F, 0x31, 0x01];

/// Whether `bytes` start with the `OpenEXR` magic number.
pub(crate) fn looks_like(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

/// One channel of the file.
struct Channel {
    /// Where its samples go in RGBA, if anywhere; luminance fills all of
    /// red, green and blue.
    target: Option<usize>,
    luminance: bool,
    /// 0 unsigned 32-bit, 1 half, 2 float.
    kind: u32,
}

impl Channel {
    const fn bytes(&self) -> usize {
        if self.kind == 1 { 2 } else { 4 }
    }
}

fn text<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], Error> {
    let rest = reader.data.get(reader.pos..).unwrap_or(&[]);
    let end = rest
        .iter()
        .take(256)
        .position(|byte| *byte == 0)
        .ok_or(reader.malformed("unterminated name"))?;
    reader.pos += end + 1;
    Ok(&rest[..end])
}

/// Undo the byte-delta predictor and the split into odd and even bytes
/// that precede run-length and ZIP compression.
fn unshuffle(mut data: Vec<u8>) -> Vec<u8> {
    for index in 1..data.len() {
        data[index] = data[index - 1].wrapping_add(data[index]).wrapping_sub(128);
    }
    let half = data.len().div_ceil(2);
    let mut out = Vec::with_capacity(data.len());
    for index in 0..data.len() {
        out.push(if index % 2 == 0 {
            data[index / 2]
        } else {
            data[half + index / 2]
        });
    }
    out
}

/// The predictor and split applied before compression.
fn shuffle(data: &[u8]) -> Vec<u8> {
    let half = data.len().div_ceil(2);
    let mut out = vec![0u8; data.len()];
    for (index, byte) in data.iter().enumerate() {
        out[if index % 2 == 0 {
            index / 2
        } else {
            half + index / 2
        }] = *byte;
    }
    for index in (1..out.len()).rev() {
        out[index] = out[index].wrapping_sub(out[index - 1]).wrapping_add(128);
    }
    out
}

fn unpack_rle(data: &[u8], expected: usize) -> Option<Vec<u8>> {
    // A packet of two bytes makes at most 128: room for more than the
    // stream can produce is never reserved.
    let mut out = Vec::with_capacity(expected.min(data.len().saturating_mul(64)));
    let mut at = 0;
    while at < data.len() {
        let count = data[at] as i8;
        at += 1;
        if count < 0 {
            let run = usize::from(count.unsigned_abs());
            out.extend_from_slice(data.get(at..at + run)?);
            at += run;
        } else {
            let value = *data.get(at)?;
            at += 1;
            out.resize(out.len() + count as usize + 1, value);
        }
        if out.len() > expected {
            return None;
        }
    }
    (out.len() == expected).then_some(out)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Exr);
    reader.skip(4)?;
    let version = reader.u32_le()?;
    if version & 0xFF != 2 {
        return Err(reader.unsupported("file format version"));
    }
    if version & 0x1A00 != 0 {
        return Err(reader.unsupported("tiled, deep or multi-part files"));
    }
    let mut channels: Vec<Channel> = Vec::new();
    let mut compression = None;
    let mut window = None;
    loop {
        let name = text(&mut reader)?;
        if name.is_empty() {
            break;
        }
        text(&mut reader)?;
        let size = reader.u32_le()? as usize;
        let value = reader.bytes(size)?;
        let mut inner = Reader::new(value, FileFormat::Exr);
        match name {
            b"channels" => {
                loop {
                    let channel = text(&mut inner)?;
                    if channel.is_empty() {
                        break;
                    }
                    let kind = inner.u32_le()?;
                    inner.skip(4)?;
                    let (x_sampling, y_sampling) = (inner.u32_le()?, inner.u32_le()?);
                    if kind > 2 {
                        return Err(reader.malformed("channel type"));
                    }
                    if (x_sampling, y_sampling) != (1, 1) {
                        return Err(reader.unsupported("subsampled channels"));
                    }
                    // A layer prefix ("diffuse.R") does not change what the
                    // channel is.
                    let base = channel
                        .rsplit(|byte| *byte == b'.')
                        .next()
                        .unwrap_or(channel);
                    let target = match base {
                        b"R" => Some(0),
                        b"G" => Some(1),
                        b"B" => Some(2),
                        b"A" => Some(3),
                        _ => None,
                    };
                    channels.push(Channel {
                        target,
                        luminance: base == b"Y",
                        kind,
                    });
                }
            }
            b"compression" => compression = Some(inner.u8()?),
            b"dataWindow" => {
                window = Some((
                    inner.i32_le()?,
                    inner.i32_le()?,
                    inner.i32_le()?,
                    inner.i32_le()?,
                ));
            }
            _ => {}
        }
    }
    let (Some(compression), Some((x_min, y_min, x_max, y_max))) = (compression, window) else {
        return Err(reader.malformed("missing compression or data window"));
    };
    if channels.is_empty() || channels.len() > 64 {
        return Err(reader.malformed("channel list"));
    }
    if !channels
        .iter()
        .any(|channel| channel.target.is_some() || channel.luminance)
    {
        return Err(reader.unsupported("a file with none of the channels R, G, B, A or Y"));
    }
    let lines_per_chunk: usize = match compression {
        0..=2 => 1,
        3 => 16,
        4..=9 => return Err(reader.unsupported("PIZ, PXR24, B44 and DWA compression")),
        _ => return Err(reader.malformed("compression method")),
    };
    let (wide, tall) = (
        i64::from(x_max) - i64::from(x_min) + 1,
        i64::from(y_max) - i64::from(y_min) + 1,
    );
    let (Ok(width), Ok(height)) = (u32::try_from(wide), u32::try_from(tall)) else {
        return Err(reader.malformed("data window"));
    };
    let out_len = limits.check(width, height, PixelFormat::Rgba32F)?;
    let (wide, tall) = (width as usize, height as usize);
    let chunk_count = tall.div_ceil(lines_per_chunk);
    let line_bytes: usize = channels.iter().map(|channel| channel.bytes() * wide).sum();
    // Every channel is decompressed, kept or not, so the stored samples
    // are held to the same limit as the picture: that bounds the work.
    let stored = line_bytes.saturating_mul(tall);
    if stored > limits.max_bytes {
        return Err(Error::TooLarge { width, height });
    }
    // Each chunk has an offset-table entry and an eight-byte header, then
    // the shortest data that can hold its lines: whole when uncompressed,
    // two bytes per 128 in a run-length stream, and for ZIP a two-byte
    // header plus deflate at its best (a 258-byte match in two bits, about
    // 1032 bytes per byte). A file shorter than that cannot be the picture
    // it names, and is refused before anything is allocated for it.
    let packed_least = match compression {
        0 => stored,
        1 => stored.div_ceil(64),
        _ => stored
            .div_ceil(1032)
            .saturating_add(chunk_count.saturating_mul(2)),
    };
    reader.require(chunk_count.saturating_mul(16).saturating_add(packed_least))?;

    // The picture is allocated once the first chunk has decoded: a file
    // that names chunks it does not hold fails before paying for it.
    let mut data: Vec<u8> = Vec::new();
    let mut table = Reader::new(bytes, FileFormat::Exr);
    table.seek(reader.pos)?;
    // Each chunk of lines may be decoded once: a table that names one
    // chunk many times would otherwise multiply the work.
    let mut seen = vec![false; chunk_count];
    for _ in 0..chunk_count {
        let offset = usize::try_from(table.u64_le()?).map_err(|_| reader.truncated())?;
        let mut chunk = Reader::new(bytes, FileFormat::Exr);
        chunk.seek(offset)?;
        let first_line = i64::from(chunk.i32_le()?) - i64::from(y_min);
        let size = chunk.u32_le()? as usize;
        let packed = chunk.bytes(size)?;
        if first_line < 0 || first_line >= tall as i64 {
            return Err(reader.malformed("chunk outside the data window"));
        }
        let first_line = first_line as usize;
        if !first_line.is_multiple_of(lines_per_chunk) {
            return Err(reader.malformed("chunk not on a chunk boundary"));
        }
        let slot = &mut seen[first_line / lines_per_chunk];
        if *slot {
            return Err(reader.malformed("chunk named twice in the offset table"));
        }
        *slot = true;
        let lines = lines_per_chunk.min(tall - first_line);
        let expected = line_bytes * lines;
        let bad = reader.malformed("compressed data");
        let raw: Vec<u8> = if size == expected || compression == 0 {
            packed.get(..expected).ok_or(reader.truncated())?.to_vec()
        } else if compression == 1 {
            unshuffle(unpack_rle(packed, expected).ok_or(bad)?)
        } else {
            let stream = packed.get(2..).ok_or(bad)?;
            let inflated = renew_png::inflate::inflate(stream, expected).map_err(|_| bad)?;
            if inflated.len() != expected {
                return Err(bad);
            }
            unshuffle(inflated)
        };
        if data.is_empty() {
            // Colour defaults to black and opaque; channels fill in what
            // they have.
            data = try_filled(out_len, 0u8, width, height)?;
            for pixel in data.chunks_exact_mut(16) {
                pixel[12..].copy_from_slice(&1.0f32.to_le_bytes());
            }
        }
        // Within a chunk: line by line, and within a line channel by
        // channel, each a run of `wide` little-endian samples.
        let mut at = 0;
        for line in first_line..first_line + lines {
            for channel in &channels {
                let size = channel.bytes();
                let samples = &raw[at..at + wide * size];
                at += wide * size;
                if channel.target.is_none() && !channel.luminance {
                    continue;
                }
                for (x, sample) in samples.chunks_exact(size).enumerate() {
                    let value = match channel.kind {
                        0 => {
                            u32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]) as f32
                        }
                        1 => half_to_f32(u16::from_le_bytes([sample[0], sample[1]])),
                        _ => f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]),
                    };
                    let pixel = &mut data[(line * wide + x) * 16..][..16];
                    let bytes = value.to_le_bytes();
                    if let Some(target) = channel.target {
                        pixel[target * 4..target * 4 + 4].copy_from_slice(&bytes);
                    } else {
                        for target in 0..3 {
                            pixel[target * 4..target * 4 + 4].copy_from_slice(&bytes);
                        }
                    }
                }
            }
        }
    }
    Image::from_raw(width, height, PixelFormat::Rgba32F, false, data)
}

/// Encode as `OpenEXR`: 32-bit float channels A, B, G and R, ZIP-compressed
/// in blocks of sixteen scanlines. Any format is accepted; colour is taken
/// to linear light first, and float images are stored exactly.
///
/// # Errors
///
/// [`Error::TooLarge`] when a size does not fit the format's 32-bit
/// fields.
pub fn encode_exr(image: &Image) -> Result<Vec<u8>, Error> {
    let (width, height) = (image.width(), image.height());
    let too_large = Error::TooLarge { width, height };
    let (Ok(x_max), Ok(y_max)) = (i32::try_from(width - 1), i32::try_from(height - 1)) else {
        return Err(too_large);
    };
    let floats = image.to_linear_f32();
    let wide = width as usize;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&2u32.to_le_bytes());
    let mut attribute = |name: &str, kind: &str, value: &[u8]| {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(kind.as_bytes());
        out.push(0);
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(value);
    };
    let mut channels = Vec::new();
    for name in *b"ABGR" {
        channels.extend_from_slice(&[name, 0]);
        channels.extend_from_slice(&2u32.to_le_bytes());
        channels.extend_from_slice(&[0; 4]);
        channels.extend_from_slice(&1u32.to_le_bytes());
        channels.extend_from_slice(&1u32.to_le_bytes());
    }
    channels.push(0);
    let mut window = [0u8; 16];
    window[8..12].copy_from_slice(&x_max.to_le_bytes());
    window[12..].copy_from_slice(&y_max.to_le_bytes());
    attribute("channels", "chlist", &channels);
    attribute("compression", "compression", &[3]);
    attribute("dataWindow", "box2i", &window);
    attribute("displayWindow", "box2i", &window);
    attribute("lineOrder", "lineOrder", &[0]);
    attribute("pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    attribute("screenWindowCenter", "v2f", &[0; 8]);
    attribute("screenWindowWidth", "float", &1.0f32.to_le_bytes());
    out.push(0);

    let chunk_count = (height as usize).div_ceil(16);
    let table_at = out.len();
    out.resize(table_at + chunk_count * 8, 0);
    for (index, rows) in floats.chunks(wide * 4 * 16).enumerate() {
        let offset = out.len() as u64;
        out[table_at + index * 8..table_at + index * 8 + 8].copy_from_slice(&offset.to_le_bytes());
        let mut raw = Vec::with_capacity(rows.len() * 4);
        for row in rows.chunks_exact(wide * 4) {
            // Channels in the file's (alphabetical) order: A, B, G, R.
            for source in [3, 2, 1, 0] {
                for pixel in row.chunks_exact(4) {
                    raw.extend_from_slice(&pixel[source].to_le_bytes());
                }
            }
        }
        let packed = renew_png::write::zlib_compress(&shuffle(&raw));
        let body = if packed.len() < raw.len() {
            &packed
        } else {
            &raw
        };
        let first_line = i32::try_from(index * 16).map_err(|_| too_large)?;
        out.extend_from_slice(&first_line.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(body.len())
                .map_err(|_| too_large)?
                .to_le_bytes(),
        );
        out.extend_from_slice(body);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{shuffle, unpack_rle, unshuffle};

    #[test]
    fn the_predictor_and_split_undo_each_other() {
        for length in [0usize, 1, 2, 7, 64] {
            let data: Vec<u8> = (0..length).map(|index| (index * 37 % 251) as u8).collect();
            assert_eq!(unshuffle(shuffle(&data)), data);
        }
        // Two literals, then a run of three.
        assert_eq!(
            unpack_rle(&[0xFE, 7, 8, 2, 9], 5),
            Some(vec![7, 8, 9, 9, 9])
        );
        assert_eq!(unpack_rle(&[0xFE, 7], 5), None);
        assert_eq!(unpack_rle(&[5, 1], 5), None);
    }
}
