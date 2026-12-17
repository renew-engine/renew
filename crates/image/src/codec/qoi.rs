//! The Quite OK Image format, both ways.

use super::{FileFormat, Limits, Reader};
use crate::image::try_capacity;
use crate::{Error, Image, PixelFormat};

const INDEX: u8 = 0x00;
const DIFF: u8 = 0x40;
const LUMA: u8 = 0x80;
const RUN: u8 = 0xC0;
const RGB: u8 = 0xFE;
const RGBA: u8 = 0xFF;

fn slot(pixel: [u8; 4]) -> usize {
    (usize::from(pixel[0]) * 3
        + usize::from(pixel[1]) * 5
        + usize::from(pixel[2]) * 7
        + usize::from(pixel[3]) * 11)
        % 64
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Qoi);
    if reader.bytes(4)? != b"qoif" {
        return Err(reader.malformed("signature"));
    }
    let width = reader.u32_be()?;
    let height = reader.u32_be()?;
    let channels = reader.u8()?;
    let colour_space = reader.u8()?;
    if !matches!(channels, 3 | 4) || colour_space > 1 {
        return Err(reader.malformed("channel count or colour space"));
    }
    let len = limits.check(width, height, PixelFormat::Rgba8)?;
    // The densest chunk is a one-byte run of 62 pixels.
    reader.require((len / 4).div_ceil(62))?;
    let mut data = try_capacity(len, width, height)?;
    let mut seen = [[0u8; 4]; 64];
    let mut pixel = [0u8, 0, 0, 255];
    while data.len() < len {
        let op = reader.u8()?;
        let mut run = 1usize;
        match op {
            RGB => pixel[..3].copy_from_slice(reader.bytes(3)?),
            RGBA => pixel.copy_from_slice(reader.bytes(4)?),
            _ => match op & 0xC0 {
                INDEX => pixel = seen[usize::from(op & 63)],
                DIFF => {
                    pixel[0] = pixel[0].wrapping_add((op >> 4) & 3).wrapping_sub(2);
                    pixel[1] = pixel[1].wrapping_add((op >> 2) & 3).wrapping_sub(2);
                    pixel[2] = pixel[2].wrapping_add(op & 3).wrapping_sub(2);
                }
                LUMA => {
                    let next = reader.u8()?;
                    let green = (op & 63).wrapping_sub(32);
                    pixel[0] = pixel[0].wrapping_add(green.wrapping_sub(8).wrapping_add(next >> 4));
                    pixel[1] = pixel[1].wrapping_add(green);
                    pixel[2] = pixel[2].wrapping_add(green.wrapping_sub(8).wrapping_add(next & 15));
                }
                _ => run = usize::from(op & 63) + 1,
            },
        }
        seen[slot(pixel)] = pixel;
        for _ in 0..run.min((len - data.len()) / 4) {
            data.extend_from_slice(&pixel);
        }
    }
    Image::from_raw(width, height, PixelFormat::Rgba8, colour_space == 0, data)
}

/// Encode as QOI. The header's colour-space byte follows the image's sRGB
/// flag, and its channel count says 3 when every pixel is opaque.
///
/// # Errors
///
/// [`Error::PixelFormat`] for anything but [`PixelFormat::Rgba8`].
pub fn encode_qoi(image: &Image) -> Result<Vec<u8>, Error> {
    if image.format() != PixelFormat::Rgba8 {
        return Err(Error::PixelFormat {
            format: image.format(),
            operation: "QOI encoding",
        });
    }
    let data = image.data();
    let opaque = data.chunks_exact(4).all(|pixel| pixel[3] == 255);
    let mut out = Vec::with_capacity(14 + data.len() / 2 + 8);
    out.extend_from_slice(b"qoif");
    out.extend_from_slice(&image.width().to_be_bytes());
    out.extend_from_slice(&image.height().to_be_bytes());
    out.push(if opaque { 3 } else { 4 });
    out.push(u8::from(!image.is_srgb()));

    let mut seen = [[0u8; 4]; 64];
    let mut previous = [0u8, 0, 0, 255];
    let mut run = 0u8;
    for bytes in data.chunks_exact(4) {
        let pixel = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if pixel == previous {
            run += 1;
            if run == 62 {
                out.push(RUN | (run - 1));
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(RUN | (run - 1));
            run = 0;
        }
        let at = slot(pixel);
        if seen[at] == pixel {
            out.push(INDEX | at as u8);
        } else {
            seen[at] = pixel;
            if pixel[3] == previous[3] {
                let red = pixel[0].wrapping_sub(previous[0]) as i8;
                let green = pixel[1].wrapping_sub(previous[1]) as i8;
                let blue = pixel[2].wrapping_sub(previous[2]) as i8;
                let (red_green, blue_green) = (red.wrapping_sub(green), blue.wrapping_sub(green));
                if (-2..=1).contains(&red) && (-2..=1).contains(&green) && (-2..=1).contains(&blue)
                {
                    out.push(
                        DIFF | (((red + 2) as u8) << 4)
                            | (((green + 2) as u8) << 2)
                            | (blue + 2) as u8,
                    );
                } else if (-32..=31).contains(&green)
                    && (-8..=7).contains(&red_green)
                    && (-8..=7).contains(&blue_green)
                {
                    out.push(LUMA | (green + 32) as u8);
                    out.push((((red_green + 8) as u8) << 4) | (blue_green + 8) as u8);
                } else {
                    out.extend_from_slice(&[RGB, pixel[0], pixel[1], pixel[2]]);
                }
            } else {
                out.push(RGBA);
                out.extend_from_slice(&pixel);
            }
        }
        previous = pixel;
    }
    if run > 0 {
        out.push(RUN | (run - 1));
    }
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    Ok(out)
}
