//! The WebP container: a RIFF file holding one lossy (`VP8 `) or lossless
//! (`VP8L`) picture, with an optional separate alpha plane. An animation is
//! read as a still: its first frame on its canvas.

use super::{FileFormat, Limits, vp8, vp8l};
use crate::{Error, Image, PixelFormat};

const fn malformed(what: &'static str) -> Error {
    Error::Malformed {
        format: FileFormat::WebP,
        what,
    }
}

/// Whether `bytes` start like a WebP file.
pub(crate) fn looks_like(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

/// Rebuild an alpha plane from an `ALPH` chunk: raw or lossless-coded
/// bytes, then one of three spatial predictions undone.
fn decode_alpha(
    chunk: &[u8],
    width: usize,
    height: usize,
    limits: &Limits,
) -> Result<Vec<u8>, Error> {
    let (&head, body) = chunk.split_first().ok_or(malformed("empty alpha chunk"))?;
    let (compression, filter) = (head & 3, (head >> 2) & 3);
    let mut alpha = match compression {
        0 => body
            .get(..width * height)
            .ok_or(Error::Truncated {
                format: FileFormat::WebP,
                at: chunk.len(),
            })?
            .to_vec(),
        1 => vp8l::decode_green(body, width, height, limits)?,
        _ => return Err(malformed("alpha compression method")),
    };
    if filter != 0 {
        for index in 0..alpha.len() {
            let (x, y) = (index % width, index / width);
            let left = if x > 0 {
                i32::from(alpha[index - 1])
            } else {
                0
            };
            let above = if y > 0 {
                i32::from(alpha[index - width])
            } else {
                0
            };
            let corner = if x > 0 && y > 0 {
                i32::from(alpha[index - width - 1])
            } else {
                0
            };
            // The first row predicts from the left and the first column
            // from above, whatever the method; the first pixel from zero.
            let predicted = match (x, y, filter) {
                (0, 0, _) => 0,
                (0, _, _) | (1.., 1.., 2) => above,
                (_, 0, _) | (_, _, 1) => left,
                _ => (left + above - corner).clamp(0, 255),
            };
            alpha[index] = alpha[index].wrapping_add(predicted as u8);
        }
    }
    Ok(alpha)
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, Error> {
    if !looks_like(bytes) {
        return Err(malformed("signature"));
    }
    // The RIFF header says where the file's chunks end; bytes after that
    // (when a file is embedded in something larger) are not its own.
    let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let end = declared.saturating_add(8).clamp(12, bytes.len());
    first_picture(&bytes[12..end], limits, false)
}

/// Walk a run of chunks and decode the first picture among them. An
/// animation yields its first frame, placed on the canvas; `in_frame` is
/// set while walking the chunks inside that frame.
fn first_picture(chunks: &[u8], limits: &Limits, in_frame: bool) -> Result<Image, Error> {
    let truncated = Error::Truncated {
        format: FileFormat::WebP,
        at: chunks.len(),
    };
    let size_of = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]);
    let mut alpha_chunk: Option<&[u8]> = None;
    let mut canvas: Option<(u32, u32)> = None;
    let mut at = 0;
    while let Some(head) = chunks.get(at..at + 8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let body = chunks.get(at + 8..at + 8 + size).ok_or(truncated)?;
        match &head[..4] {
            b"VP8X" if !in_frame => {
                let header = body.get(..10).ok_or(malformed("extended header"))?;
                canvas = Some((size_of(&header[4..7]) + 1, size_of(&header[7..10]) + 1));
            }
            b"ALPH" => alpha_chunk = Some(body),
            b"VP8L" => {
                let (width, height, data) = vp8l::decode(body, limits)?;
                if canvas.is_some_and(|size| size != (width, height)) {
                    return Err(malformed("picture and canvas sizes differ"));
                }
                return Image::from_raw(width, height, PixelFormat::Rgba8, true, data);
            }
            b"VP8 " => {
                let (width, height) = vp8::dimensions(body)?;
                if canvas.is_some_and(|size| size != (width, height)) {
                    return Err(malformed("picture and canvas sizes differ"));
                }
                let frame = vp8::decode(body, limits)?;
                let mut data = frame.to_rgba()?;
                if let Some(chunk) = alpha_chunk {
                    let alpha = decode_alpha(chunk, frame.width, frame.height, limits)?;
                    for (pixel, value) in data.chunks_exact_mut(4).zip(alpha) {
                        pixel[3] = value;
                    }
                }
                return Image::from_raw(width, height, PixelFormat::Rgba8, true, data);
            }
            b"ANMF" if !in_frame => {
                // The frame's offset (in units of two pixels), then its own
                // chunks. The canvas starts transparent, so drawing the
                // first frame is a copy.
                let header = body.get(..16).ok_or(malformed("animation frame header"))?;
                let (x, y) = (size_of(&header[..3]), size_of(&header[3..6]));
                let (width, height) = canvas.ok_or(malformed("an animation without a canvas"))?;
                limits.check(width, height, PixelFormat::Rgba8)?;
                let frame = first_picture(&body[16..], limits, true)?;
                let mut whole = Image::new(width, height, PixelFormat::Rgba8)?;
                whole.set_srgb(true);
                crate::ops::blit(&mut whole, &frame, i64::from(x) * 2, i64::from(y) * 2);
                return Ok(whole);
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at += 8 + size + (size & 1);
    }
    Err(if at >= chunks.len() && !chunks.is_empty() {
        malformed("no picture chunk")
    } else {
        truncated
    })
}
