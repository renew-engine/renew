//! Flips, quarter turns, crops and copies. All of them move whole pixels,
//! so every format passes through bit for bit.

use super::convert::convert;
use crate::{Error, Image};

/// Build an image of `width` × `height` whose pixel `(x, y)` is the
/// source's pixel at `from(x, y)`.
fn remap(image: &Image, width: u32, height: u32, from: impl Fn(u32, u32) -> (u32, u32)) -> Image {
    let size = image.format().bytes_per_pixel();
    let source_width = image.width() as usize;
    let source = image.data();
    let mut data = Vec::with_capacity(width as usize * height as usize * size);
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = from(x, y);
            let at = (sy as usize * source_width + sx as usize) * size;
            data.extend_from_slice(source.get(at..at + size).unwrap_or(&[0; 16][..size]));
        }
    }
    Image::from_parts(width, height, image.format(), image.is_srgb(), data)
}

/// Mirror left to right.
#[must_use]
pub fn flip_horizontal(image: &Image) -> Image {
    let width = image.width();
    remap(image, width, image.height(), |x, y| (width - 1 - x, y))
}

/// Mirror top to bottom.
#[must_use]
pub fn flip_vertical(image: &Image) -> Image {
    let stride = image.stride();
    let mut data = Vec::with_capacity(image.data().len());
    for row in image.data().chunks_exact(stride).rev() {
        data.extend_from_slice(row);
    }
    Image::from_parts(
        image.width(),
        image.height(),
        image.format(),
        image.is_srgb(),
        data,
    )
}

/// Turn a quarter turn clockwise; width and height swap.
#[must_use]
pub fn rotate90(image: &Image) -> Image {
    let height = image.height();
    remap(image, height, image.width(), |x, y| (y, height - 1 - x))
}

/// Turn half a turn.
#[must_use]
pub fn rotate180(image: &Image) -> Image {
    let (width, height) = (image.width(), image.height());
    remap(image, width, height, |x, y| (width - 1 - x, height - 1 - y))
}

/// Turn a quarter turn anticlockwise; width and height swap.
#[must_use]
pub fn rotate270(image: &Image) -> Image {
    let width = image.width();
    remap(image, image.height(), width, |x, y| (width - 1 - y, x))
}

/// Undo an Exif orientation (1 to 8) so the picture is upright. Values
/// outside that range, and 1, return the image unchanged.
#[must_use]
pub fn orient(image: &Image, exif_orientation: u8) -> Image {
    match exif_orientation {
        2 => flip_horizontal(image),
        3 => rotate180(image),
        4 => flip_vertical(image),
        5 => rotate90(&flip_vertical(image)),
        6 => rotate90(image),
        7 => rotate270(&flip_vertical(image)),
        8 => rotate270(image),
        _ => image.clone(),
    }
}

/// Copy out the rectangle at `(x, y)` of `width` × `height` pixels.
///
/// # Errors
///
/// [`Error::OutOfBounds`] when the rectangle is empty or leaves the image.
pub fn crop(image: &Image, x: u32, y: u32, width: u32, height: u32) -> Result<Image, Error> {
    Ok(image.view_rect(x, y, width, height)?.to_image())
}

/// Copy `source` into `target` with its top-left corner at `(x, y)`,
/// clipped to the target. Pixels are replaced, not blended. A source in
/// another format or transfer curve is converted to the target's first.
pub fn blit(target: &mut Image, source: &Image, x: i64, y: i64) {
    let converted;
    let source = if source.format() == target.format() && source.is_srgb() == target.is_srgb() {
        source
    } else {
        converted = convert(source, target.format(), target.is_srgb());
        &converted
    };
    let size = target.format().bytes_per_pixel();
    let (target_width, target_height) = (i64::from(target.width()), i64::from(target.height()));
    let (width, height) = (i64::from(source.width()), i64::from(source.height()));
    let first_x = x.max(0);
    let last_x = x.saturating_add(width).min(target_width);
    if first_x >= last_x {
        return;
    }
    let count = (last_x - first_x) as usize * size;
    for row in 0..height {
        let target_y = y.saturating_add(row);
        if target_y < 0 || target_y >= target_height {
            continue;
        }
        let from = (first_x - x) as usize * size;
        let to = first_x as usize * size;
        let line = source.row(row as u32);
        if let (Some(input), Some(output)) = (
            line.get(from..from + count),
            target.row_mut(target_y as u32).get_mut(to..to + count),
        ) {
            output.copy_from_slice(input);
        }
    }
}
