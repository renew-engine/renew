//! Radiance RGBE (`.hdr`): flat, old run-length and new run-length
//! scanlines in, new run-length scanlines out.
//!
//! A pixel is three 8-bit mantissas and a shared exponent; its value is
//! `mantissa · 2^(exponent − 136)`, the reading most tools share (the
//! original adds half a unit to the mantissa — at most 1/256 brighter).

use super::{FileFormat, Limits, Reader};
use crate::image::try_filled;
use crate::{Error, Image, PixelFormat};

/// One RGBE pixel as linear RGB.
fn to_float(pixel: [u8; 4]) -> [f32; 3] {
    if pixel[3] == 0 {
        return [0.0; 3];
    }
    let scale = 2.0f32.powi(i32::from(pixel[3]) - 136);
    [
        f32::from(pixel[0]) * scale,
        f32::from(pixel[1]) * scale,
        f32::from(pixel[2]) * scale,
    ]
}

/// Linear RGB as one RGBE pixel, mantissas rounded to nearest.
fn to_rgbe(rgb: [f32; 3]) -> [u8; 4] {
    let clean = rgb.map(|value| {
        if value.is_finite() && value > 0.0 {
            value.min(1.0e38)
        } else {
            0.0
        }
    });
    let brightest = clean[0].max(clean[1]).max(clean[2]);
    if brightest < 1.0e-32 {
        return [0; 4];
    }
    // The exponent that puts the brightest mantissa in [128, 256).
    let mut exponent = brightest.log2().floor() as i32 + 1;
    loop {
        let scale = 2.0f32.powi(8 - exponent);
        let mantissas = clean.map(|value| (value * scale + 0.5).floor());
        if mantissas.iter().all(|mantissa| *mantissa < 256.0) {
            let stored = (exponent + 128).clamp(1, 255) as u8;
            return [
                mantissas[0] as u8,
                mantissas[1] as u8,
                mantissas[2] as u8,
                stored,
            ];
        }
        exponent += 1;
    }
}

fn next_line<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8], Error> {
    let rest = reader.data.get(reader.pos..).unwrap_or(&[]);
    let end = rest
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or(reader.truncated())?;
    reader.pos += end + 1;
    Ok(rest[..end].strip_suffix(b"\r").unwrap_or(&rest[..end]))
}

pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, Error> {
    let mut reader = Reader::new(bytes, FileFormat::Hdr);
    if !next_line(&mut reader)?.starts_with(b"#?") {
        return Err(reader.malformed("signature"));
    }
    loop {
        let line = next_line(&mut reader)?;
        if line.is_empty() {
            break;
        }
        if line
            .strip_prefix(b"FORMAT=")
            .is_some_and(|format| format != b"32-bit_rle_rgbe")
        {
            return Err(reader.unsupported("a pixel format other than 32-bit_rle_rgbe"));
        }
    }
    // "-Y height +X width" and its seven relatives.
    let line = next_line(&mut reader)?;
    let fields: Vec<&[u8]> = line
        .split(|byte| *byte == b' ')
        .filter(|field| !field.is_empty())
        .collect();
    let number = |field: &[u8]| -> Option<u32> { std::str::from_utf8(field).ok()?.parse().ok() };
    let &[first_axis, first, second_axis, second] = fields.as_slice() else {
        return Err(reader.malformed("resolution line"));
    };
    let (Some(lines), Some(length)) = (number(first), number(second)) else {
        return Err(reader.malformed("resolution line"));
    };
    let rows_first = match (first_axis, second_axis) {
        (b"-Y" | b"+Y", b"+X" | b"-X") => true,
        (b"+X" | b"-X", b"-Y" | b"+Y") => false,
        _ => return Err(reader.malformed("resolution line")),
    };
    let (width, height) = if rows_first {
        (length, lines)
    } else {
        (lines, length)
    };
    let y_axis = if rows_first { first_axis } else { second_axis };
    let x_axis = if rows_first { second_axis } else { first_axis };
    let (flip_y, flip_x) = (y_axis == b"+Y", x_axis == b"-X");
    let out_len = limits.check(width, height, PixelFormat::Rgba32F)?;
    let (wide, tall) = (width as usize, height as usize);
    let (lines, length) = (lines as usize, length as usize);

    // The shortest a scanline can be: one pixel, then as many repeat
    // markers as it takes to name the rest of the line.
    let markers = match length {
        0..=1 => 0,
        2..=256 => 1,
        257..=65_791 => 2,
        _ => 3,
    };
    reader.require(lines.saturating_mul(4 + 4 * markers))?;
    // Scanlines in file order, kept as the file's four bytes per pixel:
    // the buffer grows only with lines the file actually holds, so a short
    // file never pays for the whole picture, and it never grows past the
    // picture.
    let total = lines * length;
    let mut stored: Vec<[u8; 4]> = Vec::new();
    for _ in 0..lines {
        if stored.capacity() - stored.len() < length {
            let target = stored.len().saturating_mul(2).clamp(length, total);
            stored
                .try_reserve_exact(target - stored.len())
                .map_err(|_| Error::TooLarge { width, height })?;
        }
        let start = stored.len();
        stored.resize(start + length, [0; 4]);
        read_scanline(&mut reader, &mut stored[start..])?;
    }
    // The file has proved it holds every line: now the picture, once and
    // exactly, with each line put where the axes say — across for rows,
    // down for columns.
    let mut data = try_filled(out_len, 0u8, width, height)?;
    for (line, pixels) in stored.chunks_exact(length.max(1)).enumerate() {
        for (along, pixel) in pixels.iter().enumerate() {
            let (x, y) = if rows_first {
                (along, line)
            } else {
                (line, along)
            };
            let x = if flip_x { wide - 1 - x } else { x };
            let y = if flip_y { tall - 1 - y } else { y };
            let [r, g, b] = to_float(*pixel);
            let target = &mut data[(y * wide + x) * 16..][..16];
            for (slot, value) in target.chunks_exact_mut(4).zip([r, g, b, 1.0]) {
                slot.copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    Image::from_raw(width, height, PixelFormat::Rgba32F, false, data)
}

fn read_scanline(reader: &mut Reader<'_>, scan: &mut [[u8; 4]]) -> Result<(), Error> {
    let length = scan.len();
    let head = reader.bytes(4)?;
    let new_style = (8..=0x7FFF).contains(&length)
        && head[0] == 2
        && head[1] == 2
        && usize::from(u16::from_be_bytes([head[2], head[3]])) == length;
    if new_style {
        // Each of the four channels is run-length encoded on its own.
        for channel in 0..4 {
            let mut at = 0;
            while at < length {
                let count = reader.u8()?;
                let (run, repeat) = if count > 128 {
                    (usize::from(count - 128), true)
                } else {
                    (usize::from(count), false)
                };
                if run == 0 || at + run > length {
                    return Err(reader.malformed("run length"));
                }
                if repeat {
                    let value = reader.u8()?;
                    for pixel in &mut scan[at..at + run] {
                        pixel[channel] = value;
                    }
                } else {
                    for (pixel, value) in scan[at..at + run].iter_mut().zip(reader.bytes(run)?) {
                        pixel[channel] = *value;
                    }
                }
                at += run;
            }
        }
        return Ok(());
    }
    // Flat pixels, with the old scheme's repeat marker: a pixel of
    // (1, 1, 1, n) repeats the one before it n times, and consecutive
    // markers shift n left by eight bits each.
    let mut pixel = [head[0], head[1], head[2], head[3]];
    let mut at = 0;
    let mut shift = 0u32;
    loop {
        if pixel[..3] == [1, 1, 1] && at > 0 {
            let repeat = usize::from(pixel[3])
                .checked_shl(shift)
                .unwrap_or(usize::MAX);
            let previous = scan[at - 1];
            let end = at.saturating_add(repeat).min(length);
            scan[at..end].fill(previous);
            at = end;
            shift += 8;
        } else {
            scan[at] = pixel;
            at += 1;
            shift = 0;
        }
        if at >= length {
            return Ok(());
        }
        let next = reader.bytes(4)?;
        pixel = [next[0], next[1], next[2], next[3]];
    }
}

/// Encode as Radiance HDR with run-length encoded scanlines. Any format is
/// accepted: colour is taken to linear light first, and alpha is dropped.
///
/// # Errors
///
/// None today; the `Result` leaves room for size limits.
pub fn encode_hdr(image: &Image) -> Result<Vec<u8>, Error> {
    let floats = image.to_linear_f32();
    let width = image.width() as usize;
    let mut out = Vec::with_capacity(64 + floats.len());
    out.extend_from_slice(b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n");
    out.extend_from_slice(format!("-Y {} +X {}\n", image.height(), image.width()).as_bytes());
    let mut scan = vec![[0u8; 4]; width];
    let mut channel = vec![0u8; width];
    for row in floats.chunks_exact(width * 4) {
        for (pixel, value) in scan.iter_mut().zip(row.chunks_exact(4)) {
            *pixel = to_rgbe([value[0], value[1], value[2]]);
        }
        if !(8..=0x7FFF).contains(&width) {
            for pixel in &scan {
                out.extend_from_slice(pixel);
            }
            continue;
        }
        out.extend_from_slice(&[2, 2, (width >> 8) as u8, width as u8]);
        for index in 0..4 {
            for (value, pixel) in channel.iter_mut().zip(&scan) {
                *value = pixel[index];
            }
            let mut at = 0;
            while at < width {
                let mut run = 1;
                while at + run < width && run < 127 && channel[at + run] == channel[at] {
                    run += 1;
                }
                if run >= 3 {
                    out.push(128 + run as u8);
                    out.push(channel[at]);
                    at += run;
                    continue;
                }
                // Literals up to the next run of three or more.
                let mut span = 1;
                while at + span < width
                    && span < 128
                    && !(at + span + 2 < width
                        && channel[at + span] == channel[at + span + 1]
                        && channel[at + span] == channel[at + span + 2])
                {
                    span += 1;
                }
                out.push(span as u8);
                out.extend_from_slice(&channel[at..at + span]);
                at += span;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{to_float, to_rgbe};

    #[test]
    fn rgbe_keeps_values_within_one_part_in_two_hundred() {
        for value in [
            0.0f32, 1.0e-6, 0.001, 0.18, 0.5, 1.0, 1.5, 255.0, 4096.5, 1.0e9,
        ] {
            let [r, g, b] = to_float(to_rgbe([value, value * 0.5, value * 0.25]));
            assert!(
                (r - value).abs() <= value / 200.0,
                "{value} came back as {r}"
            );
            assert!((g - value * 0.5).abs() <= value / 200.0);
            assert!((b - value * 0.25).abs() <= value / 200.0);
        }
        assert_eq!(to_float(to_rgbe([1.0, 1.0, 1.0])), [1.0, 1.0, 1.0]);
        assert_eq!(to_rgbe([f32::NAN, -1.0, 0.0]), [0; 4]);
    }
}
