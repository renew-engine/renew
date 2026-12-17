//! Rectangle packing and texture atlases.
//!
//! [`pack_rects`] places rectangles in a fixed bin with the skyline
//! bottom-left heuristic: the bin's occupied top edge is kept as a list of
//! horizontal segments, and each rectangle goes where it ends up lowest.
//! [`build_atlas`] sizes a bin, packs images into it and copies them in,
//! with padding between them and their edge pixels extruded outwards so
//! bilinear filtering and mip mapping do not bleed neighbours in.

use crate::{Error, Image, ops};

/// A placed rectangle, in pixels from the top-left of the bin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// One run of the skyline: from `x`, `width` wide, occupied up to `y`.
#[derive(Clone, Copy)]
struct Segment {
    x: u32,
    y: u32,
    width: u32,
}

/// Where a `width`-wide rectangle would rest if its left edge sat at the
/// start of segment `first`; `None` when it would leave the bin.
fn rest(skyline: &[Segment], first: usize, width: u32, bin_width: u32) -> Option<u32> {
    let x = skyline[first].x;
    if x.checked_add(width)? > bin_width {
        return None;
    }
    let mut y = 0;
    let mut covered = 0u32;
    for segment in &skyline[first..] {
        y = y.max(segment.y);
        covered = covered.saturating_add(segment.width);
        if covered >= width {
            break;
        }
    }
    Some(y)
}

/// Pack rectangles of the given `(width, height)` sizes into a bin of
/// `width` × `height`, at least `spacing` pixels apart. Returns one
/// [`Rect`] per size, in input order, or `None` when they do not all fit.
///
/// Rectangles are never rotated. Placement is deterministic.
#[must_use]
pub fn pack_rects(
    sizes: &[(u32, u32)],
    width: u32,
    height: u32,
    spacing: u32,
) -> Option<Vec<Rect>> {
    // Spacing is packed as part of each rectangle, with the bin grown by
    // one spacing so none is wasted along the far edges.
    let bin_width = width.checked_add(spacing)?;
    let bin_height = height.checked_add(spacing)?;
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|index| {
        let (w, h) = sizes[*index];
        (std::cmp::Reverse(h), std::cmp::Reverse(w), *index)
    });
    let mut skyline = vec![Segment {
        x: 0,
        y: 0,
        width: bin_width,
    }];
    let mut placed = vec![Rect::default(); sizes.len()];
    for index in order {
        let (rect_width, rect_height) = sizes[index];
        if rect_width == 0 || rect_height == 0 {
            continue;
        }
        let padded_width = rect_width.checked_add(spacing)?;
        let padded_height = rect_height.checked_add(spacing)?;
        // The lowest resting place; ties go to the narrowest segment, then
        // the leftmost.
        let mut best: Option<(u32, u32, usize)> = None;
        for first in 0..skyline.len() {
            let Some(y) = rest(&skyline, first, padded_width, bin_width) else {
                continue;
            };
            if y.checked_add(padded_height)? > bin_height {
                continue;
            }
            let key = (y, skyline[first].width, first);
            if best.is_none_or(|current| key < current) {
                best = Some(key);
            }
        }
        let (y, _, first) = best?;
        let x = skyline[first].x;
        placed[index] = Rect {
            x,
            y,
            width: rect_width,
            height: rect_height,
        };
        // Raise the skyline under the rectangle.
        let end = x + padded_width;
        let mut after = first;
        while after < skyline.len() && skyline[after].x + skyline[after].width <= end {
            after += 1;
        }
        if let Some(cut) = skyline.get_mut(after).filter(|cut| cut.x < end) {
            cut.width -= end - cut.x;
            cut.x = end;
        }
        skyline.splice(
            first..after,
            [Segment {
                x,
                y: y + padded_height,
                width: padded_width,
            }],
        );
        // Merge neighbours at one height.
        let mut at = 0;
        while at + 1 < skyline.len() {
            if skyline[at].y == skyline[at + 1].y {
                skyline[at].width += skyline[at + 1].width;
                skyline.remove(at + 1);
            } else {
                at += 1;
            }
        }
    }
    Some(placed)
}

/// How to build an atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasOptions {
    /// The largest side the atlas may have.
    pub max_size: u32,
    /// Empty (transparent) pixels kept between entries, beyond any
    /// extrusion.
    pub padding: u32,
    /// How many pixels each entry's edge is repeated outwards.
    pub extrude: u32,
    /// Keep both sides powers of two.
    pub power_of_two: bool,
}

impl Default for AtlasOptions {
    /// Up to 4096 a side, two pixels of padding, one of extrusion, powers
    /// of two.
    fn default() -> Self {
        Self {
            max_size: 4096,
            padding: 2,
            extrude: 1,
            power_of_two: true,
        }
    }
}

/// A packed atlas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Atlas {
    /// The atlas, in the format of the first image.
    pub image: Image,
    /// Where each input image's own pixels are (extrusion excluded), in
    /// input order.
    pub rects: Vec<Rect>,
}

/// Pack `images` into the smallest atlas the options allow.
///
/// The atlas takes the first image's format and sRGB flag; others are
/// converted. Unused pixels are zero (transparent black).
///
/// # Errors
///
/// [`Error::ZeroExtent`] when there are no images, and [`Error::AtlasFull`]
/// when they do not fit within [`AtlasOptions::max_size`].
pub fn build_atlas(images: &[&Image], options: &AtlasOptions) -> Result<Atlas, Error> {
    let first = images.first().ok_or(Error::ZeroExtent {
        width: 0,
        height: 0,
    })?;
    let border = options.extrude.saturating_mul(2);
    let mut sizes = Vec::with_capacity(images.len());
    let (mut area, mut widest, mut tallest) = (0u64, 1u32, 1u32);
    for image in images {
        let width = image.width().checked_add(border).ok_or(Error::AtlasFull)?;
        let height = image.height().checked_add(border).ok_or(Error::AtlasFull)?;
        sizes.push((width, height));
        let padding = u64::from(options.padding);
        area = area.saturating_add((u64::from(width) + padding) * (u64::from(height) + padding));
        widest = widest.max(width);
        tallest = tallest.max(height);
    }

    // Start from the smallest bin the total area allows and grow the
    // shorter side until everything fits, so the atlas stays near square.
    let fit = |value: u64| -> u32 {
        let value = u32::try_from(value.max(1)).unwrap_or(u32::MAX);
        if options.power_of_two {
            value.checked_next_power_of_two().unwrap_or(u32::MAX)
        } else {
            value
        }
    };
    let side = (area as f64).sqrt().ceil() as u64;
    let mut width = fit(side.max(u64::from(widest)));
    let mut height = fit(area.div_ceil(u64::from(width)).max(u64::from(tallest)));
    let rects = loop {
        if width > options.max_size || height > options.max_size {
            return Err(Error::AtlasFull);
        }
        if let Some(rects) = pack_rects(&sizes, width, height, options.padding) {
            break rects;
        }
        let step = |value: u32| {
            if options.power_of_two {
                value.saturating_mul(2)
            } else {
                value.saturating_add((value / 8).max(1))
            }
        };
        if height < width {
            height = step(height);
        } else {
            width = step(width);
        }
    };

    let mut atlas = Image::new(width, height, first.format())?;
    atlas.set_srgb(first.is_srgb());
    let size = first.format().bytes_per_pixel();
    let extrude = options.extrude as usize;
    let mut inner = Vec::with_capacity(rects.len());
    for (image, rect) in images.iter().zip(&rects) {
        let converted;
        let source = if image.format() == first.format() && image.is_srgb() == first.is_srgb() {
            *image
        } else {
            converted = ops::convert(image, first.format(), first.is_srgb());
            &converted
        };
        let (wide, tall) = (source.width() as usize, source.height() as usize);
        // Every pixel of the extruded rectangle copies the nearest pixel
        // of the image.
        for y in 0..tall + extrude * 2 {
            let from_row = source.row(y.saturating_sub(extrude).min(tall - 1) as u32);
            let target_row = atlas.row_mut(rect.y + y as u32);
            for x in 0..wide + extrude * 2 {
                let from = x.saturating_sub(extrude).min(wide - 1) * size;
                let to = (rect.x as usize + x) * size;
                if let (Some(input), Some(output)) = (
                    from_row.get(from..from + size),
                    target_row.get_mut(to..to + size),
                ) {
                    output.copy_from_slice(input);
                }
            }
        }
        inner.push(Rect {
            x: rect.x + options.extrude,
            y: rect.y + options.extrude,
            width: image.width(),
            height: image.height(),
        });
    }
    Ok(Atlas {
        image: atlas,
        rects: inner,
    })
}
