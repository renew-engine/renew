//! Nine-slice layout: a panel, button or frame drawn at any size from
//! one atlas region, its corners kept whole and its edges and centre
//! stretched or tiled.
//!
//! [`NineSlice::sprites`] turns a destination rectangle into the
//! axis-aligned [`Sprite`]s that cover it exactly; the caller tints or
//! pushes them as it likes. Pure arithmetic, no device, no allocation.
//! Coordinates are y-down, in whatever space the sprites are drawn in.

use renew_math::{Rect, Vec2};

use crate::{Sprite, SubRegion, cut_to};

/// How a nine-slice edge or centre fills its length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SliceFill {
    /// One copy stretched to the length.
    #[default]
    Stretch,
    /// Copies at their natural size from the top-left, the last one cut
    /// short so it samples exactly the texels an uncut copy would have
    /// shown there.
    Tile,
    /// `max(1, round(length / natural))` copies, each stretched a little
    /// to fit exactly: whole copies only, never a cut one.
    TileFit,
}

/// A region sliced into a three-by-three grid by four margins: corners
/// drawn whole, edges and centre filled to any size.
///
/// When the destination is smaller than two margins together on an
/// axis, both margins shrink in proportion and the middle disappears.
/// Margins that add up to more than the source shrink the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NineSlice {
    /// The atlas texels of the whole, unsliced art.
    pub source: SubRegion,
    /// The slice lines as distances from the source's edges, in texels:
    /// `[left, top, right, bottom]`. Negative values act as zero.
    pub margins: [f32; 4],
    /// How the four edges fill their length. Each edge keeps its
    /// margin's thickness and fills only along its length.
    pub edges: SliceFill,
    /// How the centre fills, on both axes.
    pub center: SliceFill,
    /// Destination units per margin texel: `2.0` draws the corners, the
    /// edge thickness and the natural tile size twice as large. `1.0` by
    /// default. A value that is not positive and finite draws no
    /// margins.
    pub margin_scale: f32,
    /// Whether the centre is drawn; `false` for a frame with a hole.
    /// `true` by default.
    pub draw_center: bool,
}

impl NineSlice {
    /// `source` sliced by `margins` (`[left, top, right, bottom]`, in
    /// texels), every part stretched, at one destination unit per
    /// texel, centre drawn.
    #[must_use]
    pub fn new(source: impl Into<SubRegion>, margins: [f32; 4]) -> Self {
        Self {
            source: source.into(),
            margins,
            edges: SliceFill::Stretch,
            center: SliceFill::Stretch,
            margin_scale: 1.0,
            draw_center: true,
        }
    }

    /// The same slice with its edges filled by `fill`.
    #[must_use]
    pub const fn with_edges(mut self, fill: SliceFill) -> Self {
        self.edges = fill;
        self
    }

    /// The same slice with its centre filled by `fill`.
    #[must_use]
    pub const fn with_center(mut self, fill: SliceFill) -> Self {
        self.center = fill;
        self
    }

    /// The same slice at `scale` destination units per margin texel.
    #[must_use]
    pub const fn with_margin_scale(mut self, scale: f32) -> Self {
        self.margin_scale = scale;
        self
    }

    /// The same slice with the centre drawn or left out.
    #[must_use]
    pub const fn with_draw_center(mut self, draw: bool) -> Self {
        self.draw_center = draw;
        self
    }

    /// The smallest destination size that shows the margins at full
    /// size: the margins on each axis together, times the scale. Below
    /// it the margins shrink.
    #[must_use]
    pub fn min_size(&self) -> Vec2 {
        let (columns, rows) = self.source_lines();
        let scale = self.scale();
        Vec2::new(
            (columns[1] - columns[0] + columns[3] - columns[2]) * scale,
            (rows[1] - rows[0] + rows[3] - rows[2]) * scale,
        )
    }

    /// Emit the sprites that draw this slice over `dest` (y-down), in
    /// rows from the top-left: corner, edge, corner; edge, centre, edge;
    /// corner, edge, corner, with tiled parts emitting their copies left
    /// to right, then top to bottom. The pieces meet without gaps or
    /// overlap and cover `dest` exactly. Pieces of zero area are not
    /// emitted, so an empty `dest` emits nothing.
    pub fn sprites(&self, dest: Rect, mut sink: impl FnMut(Sprite)) {
        if !(dest.width() > 0.0 && dest.height() > 0.0) {
            return;
        }
        let (sx, sy) = self.source_lines();
        let scale = self.scale();
        let dx = lines(
            dest.min.x,
            dest.max.x,
            (sx[1] - sx[0]) * scale,
            (sx[3] - sx[2]) * scale,
        );
        let dy = lines(
            dest.min.y,
            dest.max.y,
            (sy[1] - sy[0]) * scale,
            (sy[3] - sy[2]) * scale,
        );
        let texels = Vec2::new(sx[2] - sx[1], sy[2] - sy[1]);
        let natural = texels * scale;
        for row in 0..3 {
            for column in 0..3 {
                let middle = (column == 1, row == 1);
                let fill = match middle {
                    (true, true) if !self.draw_center => continue,
                    (true, true) => self.center,
                    _ => self.edges,
                };
                let along = |is_middle: bool| {
                    if is_middle { fill } else { SliceFill::Stretch }
                };
                let source = SubRegion {
                    x: sx[column],
                    y: sy[row],
                    width: sx[column + 1] - sx[column],
                    height: sy[row + 1] - sy[row],
                };
                let x = Axis::new(
                    dx[column],
                    dx[column + 1],
                    natural.x,
                    texels.x,
                    along(middle.0),
                );
                let y = Axis::new(dy[row], dy[row + 1], natural.y, texels.y, along(middle.1));
                piece(source, x, y, &mut sink);
            }
        }
    }

    /// How many sprites [`NineSlice::sprites`] emits for `dest`, for
    /// sizing a buffer first. Walks the same layout without building a
    /// buffer, so it always agrees.
    #[must_use]
    pub fn count(&self, dest: Rect) -> usize {
        let mut count = 0;
        self.sprites(dest, |_| count += 1);
        count
    }

    /// The margin scale, or zero when it is not positive and finite.
    fn scale(&self) -> f32 {
        if self.margin_scale > 0.0 && self.margin_scale.is_finite() {
            self.margin_scale
        } else {
            0.0
        }
    }

    /// The four slice lines across the source on each axis, in texels.
    fn source_lines(&self) -> ([f32; 4], [f32; 4]) {
        let [left, top, right, bottom] = self.margins;
        let s = self.source;
        (
            lines(s.x, s.x + s.width, left, right),
            lines(s.y, s.y + s.height, top, bottom),
        )
    }
}

/// The four lines slicing `[start, end]` by margins `low` and `high`
/// (negative or NaN acts as zero). When the margins do not fit they
/// shrink in proportion and the two middle lines meet.
fn lines(start: f32, end: f32, low: f32, high: f32) -> [f32; 4] {
    let (low, high) = (low.max(0.0), high.max(0.0));
    let length = end - start;
    if low + high < length {
        return [start, start + low, end - high, end];
    }
    let at = if low + high > 0.0 {
        length.mul_add(low / (low + high), start)
    } else {
        start
    };
    [start, at, at, end]
}

/// How one axis of one piece is filled.
#[derive(Clone, Copy)]
struct Axis {
    /// Where the piece starts on this axis.
    start: f32,
    /// Where it ends.
    end: f32,
    /// One uncut copy's length, for tiling.
    natural: f32,
    /// How many copies fill it.
    copies: u32,
    /// How they fill it; tiling with no natural size stretches.
    fill: SliceFill,
}

/// The most copies a tiled segment lays along one axis. Past it the
/// segment lays this many, stretched to fit exactly ([`SliceFill::TileFit`]),
/// so a tiny middle in a large rectangle cannot ask for millions of
/// sprites.
pub const MAX_TILE_COPIES: u32 = 256;

impl Axis {
    /// `natural` is one copy's length in destination units, `texels` the
    /// source segment's length; a segment under one texel has nothing to
    /// repeat and stretches.
    fn new(start: f32, end: f32, natural: f32, texels: f32, fill: SliceFill) -> Self {
        let length = end - start;
        let ratio = length / natural;
        let tileable = natural > 0.0 && texels >= 1.0 && ratio.is_finite();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a whole, non-negative copy count; the cast saturates"
        )]
        let (fill, copies) = match fill {
            SliceFill::Tile if tileable => (fill, ratio.ceil().max(1.0) as u32),
            SliceFill::TileFit if tileable => (fill, ratio.round().max(1.0) as u32),
            _ => (SliceFill::Stretch, 1),
        };
        let (fill, copies) = if copies > MAX_TILE_COPIES {
            (SliceFill::TileFit, MAX_TILE_COPIES)
        } else {
            (fill, copies)
        };
        Self {
            start,
            end,
            natural,
            copies,
            fill,
        }
    }

    /// Copy `index`'s start and length before any cut. Neighbouring
    /// copies share the line between them exactly.
    #[allow(
        clippy::cast_precision_loss,
        reason = "copy indices are far below 2^24 for any drawable piece"
    )]
    fn copy(&self, index: u32) -> (f32, f32) {
        let k = index as f32;
        match self.fill {
            SliceFill::Stretch => (self.start, self.end - self.start),
            SliceFill::Tile => {
                let at = self.natural.mul_add(k, self.start);
                if index + 1 >= self.copies {
                    // The last copy keeps its natural length and is cut.
                    (at, self.natural)
                } else {
                    (at, self.natural.mul_add(k + 1.0, self.start) - at)
                }
            }
            SliceFill::TileFit => {
                let line = |i: u32| {
                    if i >= self.copies {
                        self.end
                    } else {
                        (self.end - self.start).mul_add(i as f32 / self.copies as f32, self.start)
                    }
                };
                let at = line(index);
                (at, line(index + 1) - at)
            }
        }
    }
}

/// Emit the copies filling one piece, each cut to the piece.
fn piece(source: SubRegion, x: Axis, y: Axis, sink: &mut impl FnMut(Sprite)) {
    let clip = [x.start, y.start, x.end, y.end];
    for row in 0..y.copies {
        let (top, height) = y.copy(row);
        for column in 0..x.copies {
            let (left, width) = x.copy(column);
            if let Some((rect, cut)) = cut_to([left, top, width, height], source, clip) {
                sink(Sprite::new(cut, rect[0], rect[1]).size(rect[2], rect[3]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thin_middle_cannot_ask_for_millions_of_sprites() {
        let tiny = NineSlice::new(
            SubRegion {
                x: 0.0,
                y: 0.0,
                width: 16.0,
                height: 16.0,
            },
            [7.99; 4],
        )
        .with_edges(SliceFill::Tile)
        .with_center(SliceFill::Tile);
        // The middle is 0.02 texels: nothing to repeat, so it stretches.
        let small = tiny.count(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        assert_eq!(small, 9);
        let wide = NineSlice::new(
            SubRegion {
                x: 0.0,
                y: 0.0,
                width: 3.0,
                height: 3.0,
            },
            [1.0; 4],
        )
        .with_center(SliceFill::Tile);
        let dest = Rect::from_xywh(0.0, 0.0, 100_000.0, 100_000.0);
        let many = wide.count(dest);
        let cap = MAX_TILE_COPIES as usize;
        assert!(many <= cap * cap + 4 * cap + 4, "{many}");
        // The capped pieces still cover the rectangle exactly.
        let mut covered = 0.0f64;
        wide.sprites(dest, |s| {
            covered += f64::from(s.width) * f64::from(s.height);
        });
        assert!((covered - 1e10).abs() < 1e10 * 1e-4, "{covered}");
    }

    fn slice() -> NineSlice {
        // A 12x12 source with 4-texel margins: a 4x4 middle.
        NineSlice::new(
            SubRegion {
                x: 100.0,
                y: 50.0,
                width: 12.0,
                height: 12.0,
            },
            [4.0, 4.0, 4.0, 4.0],
        )
    }

    fn collect(nine: &NineSlice, dest: Rect) -> Vec<Sprite> {
        let mut out = Vec::new();
        nine.sprites(dest, |s| out.push(s));
        assert_eq!(out.len(), nine.count(dest));
        out
    }

    /// The sprites tile `dest` exactly: total area matches and none
    /// reaches outside.
    fn covers(sprites: &[Sprite], dest: Rect) -> bool {
        let area: f32 = sprites.iter().map(|s| s.width * s.height).sum();
        let inside = sprites.iter().all(|s| {
            s.x >= dest.min.x
                && s.y >= dest.min.y
                && s.x + s.width <= dest.max.x + 1e-4
                && s.y + s.height <= dest.max.y + 1e-4
        });
        inside && (area - dest.area()).abs() < 1e-2
    }

    #[test]
    fn stretch_draws_nine_pieces_with_whole_corners() {
        let dest = Rect::from_xywh(10.0, 20.0, 100.0, 40.0);
        let sprites = collect(&slice(), dest);
        assert_eq!(sprites.len(), 9);
        assert!(covers(&sprites, dest));
        let corner = sprites[8];
        assert_eq!(
            (corner.x, corner.y, corner.width, corner.height),
            (106.0, 56.0, 4.0, 4.0)
        );
        assert_eq!(corner.source.x, 108.0);
        let centre = sprites[4];
        assert_eq!((centre.width, centre.height), (92.0, 32.0));
    }

    #[test]
    fn tiling_cuts_the_last_copy_to_the_texels_it_would_show() {
        let nine = slice()
            .with_edges(SliceFill::Tile)
            .with_center(SliceFill::Tile);
        // Middle 10 wide: two whole 4-wide copies and a cut one of 2.
        let dest = Rect::from_xywh(0.0, 0.0, 18.0, 12.0);
        let sprites = collect(&nine, dest);
        assert!(covers(&sprites, dest));
        let top: Vec<&Sprite> = sprites
            .iter()
            .filter(|s| s.y == 0.0 && (s.height - 4.0).abs() < 1e-6 && (4.0..14.0).contains(&s.x))
            .collect();
        assert_eq!(top.len(), 3);
        assert_eq!(
            (top[2].x, top[2].width, top[2].source.x, top[2].source.width),
            (12.0, 2.0, 104.0, 2.0)
        );
        // Three columns by one row of centre copies.
        assert_eq!(sprites.len(), 4 + 3 * 2 + 2 + 3);
    }

    #[test]
    fn tile_fit_uses_whole_copies_and_small_dests_shrink_the_margins() {
        let nine = slice()
            .with_center(SliceFill::TileFit)
            .with_edges(SliceFill::TileFit);
        let dest = Rect::from_xywh(0.0, 0.0, 8.0 + 4.0 * 2.6, 12.0);
        let sprites = collect(&nine, dest);
        assert!(covers(&sprites, dest));
        // round(2.6) = 3 copies along x, one along y.
        assert_eq!(sprites.len(), 4 + 3 * 2 + 2 + 3);
        let tiny = Rect::from_xywh(0.0, 0.0, 4.0, 6.0);
        let sprites = collect(&slice(), tiny);
        assert_eq!(sprites.len(), 4);
        assert!(covers(&sprites, tiny));
        assert_eq!(slice().count(Rect::from_xywh(0.0, 0.0, 0.0, 5.0)), 0);
        assert_eq!(
            slice()
                .with_draw_center(false)
                .count(Rect::from_xywh(0.0, 0.0, 30.0, 30.0)),
            8
        );
    }
}
