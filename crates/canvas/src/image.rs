//! Images: textured quads with tint, atlas regions, rotation, rounded
//! corners, nine-slice frames, tiling and fill amounts.

use renew_math::{Affine2, Color, Rect, Vec2};

use crate::affine::AffineExt;
use crate::canvas::{Canvas, ImageId, Prim, TextureRef, ordered};
use crate::instance::{
    FLAG_ALPHA_ONLY, FLAG_NO_PAD, FLAG_PAD_BOTTOM, FLAG_PAD_LEFT, FLAG_PAD_RIGHT, FLAG_PAD_TOP,
    FLAG_PREMULTIPLIED, FLAG_RADIAL_FILL, FLAG_TILED, KIND_IMAGE,
};
use crate::paint::{CornerRadii, Insets, Paint};

/// How an image is drawn into its destination rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageOptions {
    /// Multiplies the image's colour and alpha. White leaves it as it is.
    pub tint: Color,
    /// The part of the texture to draw, in normalised coordinates
    /// (`(0,0)`-`(1,1)` is all of it): an atlas region.
    pub uv: Rect,
    /// Rotation about the destination's centre, in radians.
    pub rotation: f32,
    /// Mirror left to right.
    pub flip_x: bool,
    /// Mirror top to bottom.
    pub flip_y: bool,
    /// Round the destination's corners (portraits, thumbnails).
    pub radii: CornerRadii,
    /// Use only the image's alpha, as a mask for the tint: single-colour
    /// icons and stencils.
    pub alpha_mask: bool,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            tint: Color::WHITE,
            uv: Rect::from_min_max(Vec2::ZERO, Vec2::new(1.0, 1.0)),
            rotation: 0.0,
            flip_x: false,
            flip_y: false,
            radii: CornerRadii::ZERO,
            alpha_mask: false,
        }
    }
}

impl ImageOptions {
    /// The whole image, tinted.
    #[must_use]
    pub fn tinted(tint: Color) -> Self {
        Self {
            tint,
            ..Self::default()
        }
    }

    /// One region of the image, untinted.
    #[must_use]
    pub fn region(uv: Rect) -> Self {
        Self {
            uv,
            ..Self::default()
        }
    }

    /// With a tint.
    #[must_use]
    pub fn tint(mut self, tint: Color) -> Self {
        self.tint = tint;
        self
    }

    /// With a normalised source region.
    #[must_use]
    pub fn uv(mut self, uv: Rect) -> Self {
        self.uv = uv;
        self
    }

    /// With a rotation about the destination's centre.
    #[must_use]
    pub fn rotation(mut self, radians: f32) -> Self {
        self.rotation = radians;
        self
    }

    /// Mirrored left to right.
    #[must_use]
    pub fn flip_x(mut self, flip: bool) -> Self {
        self.flip_x = flip;
        self
    }

    /// Mirrored top to bottom.
    #[must_use]
    pub fn flip_y(mut self, flip: bool) -> Self {
        self.flip_y = flip;
        self
    }

    /// With rounded corners.
    #[must_use]
    pub fn radii(mut self, radii: impl Into<CornerRadii>) -> Self {
        self.radii = radii.into();
        self
    }

    /// Using only the image's alpha, coloured by the tint.
    #[must_use]
    pub fn alpha_mask(mut self, mask: bool) -> Self {
        self.alpha_mask = mask;
        self
    }
}

/// How a partly filled image reveals itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FillMethod {
    /// A bar growing sideways.
    Horizontal {
        /// Grow from the right edge instead of the left.
        from_right: bool,
    },
    /// A bar growing up or down.
    Vertical {
        /// Grow from the bottom edge instead of the top.
        from_bottom: bool,
    },
    /// A sweep around the centre: cooldown wipes.
    Radial {
        /// The angle the sweep starts at, in radians (0 = +X).
        start: f32,
        /// Sweep clockwise on screen.
        clockwise: bool,
    },
}

/// A nine-slice description: an image whose corners keep their size while
/// its edges and centre stretch or tile to fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NineSlice {
    /// The pixel size of the image (or of the region being sliced).
    pub source_size: Vec2,
    /// How far in from each side the slice lines sit, in source pixels.
    pub border: Insets,
    /// Canvas units per source pixel for the corners and edge thickness.
    pub border_scale: f32,
    /// Tile the edges and centre instead of stretching them.
    pub tile: bool,
    /// Draw the centre piece.
    pub fill_center: bool,
}

impl NineSlice {
    /// Slices `border` source pixels in from each side of an image of
    /// `source_size` pixels: stretched edges, centre drawn, corners 1:1.
    #[must_use]
    pub const fn new(source_size: Vec2, border: Insets) -> Self {
        Self {
            source_size,
            border,
            border_scale: 1.0,
            tile: false,
            fill_center: true,
        }
    }

    /// With corners drawn at `scale` canvas units per source pixel.
    #[must_use]
    pub const fn border_scale(mut self, scale: f32) -> Self {
        self.border_scale = scale;
        self
    }

    /// Tiling the edges and centre instead of stretching them.
    #[must_use]
    pub const fn tile(mut self, tile: bool) -> Self {
        self.tile = tile;
        self
    }

    /// Drawing (or leaving out) the centre piece.
    #[must_use]
    pub const fn fill_center(mut self, fill: bool) -> Self {
        self.fill_center = fill;
        self
    }
}

/// The source region of `options` with its flips applied: `[u0, v0, u1, v1]`
/// at the destination's top-left and bottom-right.
fn source_uv(options: &ImageOptions) -> [f32; 4] {
    let mut uv = [
        options.uv.min.x,
        options.uv.min.y,
        options.uv.max.x,
        options.uv.max.y,
    ];
    if options.flip_x {
        uv.swap(0, 2);
    }
    if options.flip_y {
        uv.swap(1, 3);
    }
    uv
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Canvas {
    /// The frame an image's pieces are placed in — origin at the
    /// destination's centre, turned by the image's rotation — and the
    /// destination's half size.
    fn image_frame(dest: Rect, options: &ImageOptions) -> (Affine2, [f32; 2]) {
        let r = ordered(dest);
        let center = Vec2::new(f32::midpoint(r[0], r[2]), f32::midpoint(r[1], r[3]));
        let (sin, cos) = options.rotation.sin_cos();
        (
            Affine2::frame(cos, sin, center),
            [0.5 * (r[2] - r[0]), 0.5 * (r[3] - r[1])],
        )
    }

    fn image_prim(image: ImageId, options: &ImageOptions, frame: Affine2) -> Prim {
        let mut prim = Prim::new(KIND_IMAGE, [0.0; 4]);
        prim.frame = frame;
        prim.texture = TextureRef::Image(image);
        if image.premultiplied {
            prim.flags |= FLAG_PREMULTIPLIED;
        }
        if options.alpha_mask {
            prim.flags |= FLAG_ALPHA_ONLY;
        }
        prim
    }

    /// Draw `image` into `dest`.
    pub fn image(&mut self, image: ImageId, dest: Rect, options: &ImageOptions) {
        let dest = if options.rotation == 0.0 {
            let r = self.snapped(ordered(dest));
            Rect::from_min_max(Vec2::new(r[0], r[1]), Vec2::new(r[2], r[3]))
        } else {
            dest
        };
        let (frame, half) = Self::image_frame(dest, options);
        if half[0] <= 0.0 || half[1] <= 0.0 {
            return;
        }
        let mut prim = Self::image_prim(image, options, frame);
        prim.rect = [-half[0], -half[1], half[0], half[1]];
        prim.shape0 = [half[0], half[1], 0.0, 0.0];
        prim.shape1 = options
            .radii
            .fitted(half[0] * 2.0, half[1] * 2.0)
            .to_array();
        prim.uv = source_uv(options);
        self.push(&prim, &Paint::Solid(options.tint));
    }

    /// Repeat `image` (or the region in `options.uv`) every `tile_size`
    /// across `dest`, the first tile starting `offset` from the top-left.
    pub fn tiled_image(
        &mut self,
        image: ImageId,
        dest: Rect,
        tile_size: Vec2,
        offset: Vec2,
        options: &ImageOptions,
    ) {
        let (frame, half) = Self::image_frame(dest, options);
        if half[0] <= 0.0 || half[1] <= 0.0 || tile_size.x <= 0.0 || tile_size.y <= 0.0 {
            return;
        }
        let mut prim = Self::image_prim(image, options, frame);
        prim.flags |= FLAG_TILED;
        prim.rect = [-half[0], -half[1], half[0], half[1]];
        prim.shape0 = [half[0], half[1], 0.0, 0.0];
        prim.shape1 = options
            .radii
            .fitted(half[0] * 2.0, half[1] * 2.0)
            .to_array();
        prim.uv = source_uv(options);
        prim.extra = [
            2.0 * half[0] / tile_size.x,
            2.0 * half[1] / tile_size.y,
            (-offset.x / tile_size.x).rem_euclid(1.0),
            (-offset.y / tile_size.y).rem_euclid(1.0),
        ];
        self.push(&prim, &Paint::Solid(options.tint));
    }

    /// Draw only `amount` (0 to 1) of `image`: progress bars and cooldown
    /// wipes. The visible part keeps its place; nothing is squashed.
    pub fn image_filled(
        &mut self,
        image: ImageId,
        dest: Rect,
        method: FillMethod,
        amount: f32,
        options: &ImageOptions,
    ) {
        let amount = if amount.is_nan() {
            0.0
        } else {
            amount.clamp(0.0, 1.0)
        };
        if amount <= 0.0 {
            return;
        }
        if amount >= 1.0 {
            self.image(image, dest, options);
            return;
        }
        let (frame, half) = Self::image_frame(dest, options);
        if half[0] <= 0.0 || half[1] <= 0.0 {
            return;
        }
        let mut prim = Self::image_prim(image, options, frame);
        let uv = source_uv(options);
        let radii = options
            .radii
            .fitted(half[0] * 2.0, half[1] * 2.0)
            .to_array();
        prim.shape1 = radii;
        match method {
            FillMethod::Radial { start, clockwise } => {
                prim.flags |= FLAG_RADIAL_FILL;
                prim.rect = [-half[0], -half[1], half[0], half[1]];
                prim.shape0 = [half[0], half[1], 0.0, 0.0];
                prim.uv = uv;
                prim.extra = [start, if clockwise { amount } else { -amount }, 0.0, 0.0];
            }
            FillMethod::Horizontal { from_right } => {
                let (t0, t1) = if from_right {
                    (1.0 - amount, 1.0)
                } else {
                    (0.0, amount)
                };
                let x0 = lerp(-half[0], half[0], t0);
                let x1 = lerp(-half[0], half[0], t1);
                prim.rect = [x0, -half[1], x1, half[1]];
                // The coverage box follows the visible part, so its cut
                // edge is as clean as the others.
                prim.shape0 = [0.5 * (x1 - x0), half[1], 0.0, 0.0];
                prim.shape1 = options.radii.fitted(x1 - x0, half[1] * 2.0).to_array();
                prim.uv = [lerp(uv[0], uv[2], t0), uv[1], lerp(uv[0], uv[2], t1), uv[3]];
            }
            FillMethod::Vertical { from_bottom } => {
                let (t0, t1) = if from_bottom {
                    (1.0 - amount, 1.0)
                } else {
                    (0.0, amount)
                };
                let y0 = lerp(-half[1], half[1], t0);
                let y1 = lerp(-half[1], half[1], t1);
                prim.rect = [-half[0], y0, half[0], y1];
                prim.shape0 = [half[0], 0.5 * (y1 - y0), 0.0, 0.0];
                prim.shape1 = options.radii.fitted(half[0] * 2.0, y1 - y0).to_array();
                prim.uv = [uv[0], lerp(uv[1], uv[3], t0), uv[2], lerp(uv[1], uv[3], t1)];
            }
        }
        self.push(&prim, &Paint::Solid(options.tint));
    }

    /// Draw `image` as a nine-slice frame filling `dest`: corners keep
    /// their size, edges and centre stretch or tile.
    pub fn nine_slice(
        &mut self,
        image: ImageId,
        dest: Rect,
        slice: &NineSlice,
        options: &ImageOptions,
    ) {
        let (frame, half) = Self::image_frame(dest, options);
        let (sw, sh) = (slice.source_size.x, slice.source_size.y);
        if half[0] <= 0.0 || half[1] <= 0.0 || sw <= 0.0 || sh <= 0.0 {
            return;
        }
        let (w, h) = (half[0] * 2.0, half[1] * 2.0);
        let scale = slice.border_scale.max(0.0);
        // Destination thickness of each border, shrunk together when the
        // destination is smaller than the two of them.
        let mut left = slice.border.left.max(0.0) * scale;
        let mut right = slice.border.right.max(0.0) * scale;
        let mut top = slice.border.top.max(0.0) * scale;
        let mut bottom = slice.border.bottom.max(0.0) * scale;
        if left + right > w {
            let k = w / (left + right);
            left *= k;
            right *= k;
        }
        if top + bottom > h {
            let k = h / (top + bottom);
            top *= k;
            bottom *= k;
        }
        let xs = [-half[0], -half[0] + left, half[0] - right, half[0]];
        let ys = [-half[1], -half[1] + top, half[1] - bottom, half[1]];
        let uv = source_uv(options);
        let us = [
            uv[0],
            lerp(uv[0], uv[2], slice.border.left.max(0.0) / sw),
            lerp(uv[0], uv[2], 1.0 - slice.border.right.max(0.0) / sw),
            uv[2],
        ];
        let vs = [
            uv[1],
            lerp(uv[1], uv[3], slice.border.top.max(0.0) / sh),
            lerp(uv[1], uv[3], 1.0 - slice.border.bottom.max(0.0) / sh),
            uv[3],
        ];
        let radii = options.radii.fitted(w, h).to_array();
        let source_mid = [
            (sw - slice.border.left - slice.border.right).max(1e-3) * scale.max(1e-6),
            (sh - slice.border.top - slice.border.bottom).max(1e-3) * scale.max(1e-6),
        ];
        for row in 0..3 {
            for col in 0..3 {
                if row == 1 && col == 1 && !slice.fill_center {
                    continue;
                }
                let (x0, x1) = (xs[col], xs[col + 1]);
                let (y0, y1) = (ys[row], ys[row + 1]);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let (u0, u1) = (us[col], us[col + 1]);
                let (v0, v1) = (vs[row], vs[row + 1]);
                let mut prim = Self::image_prim(image, options, frame);
                prim.flags |= FLAG_NO_PAD;
                let mut repeat = [1.0f32, 1.0];
                if slice.tile {
                    if col == 1 {
                        repeat[0] = ((x1 - x0) / source_mid[0]).max(1e-3);
                    }
                    if row == 1 {
                        repeat[1] = ((y1 - y0) / source_mid[1]).max(1e-3);
                    }
                    if repeat != [1.0, 1.0] {
                        prim.flags |= FLAG_TILED;
                        prim.extra = [repeat[0], repeat[1], 0.0, 0.0];
                    }
                }
                // Only the sides that are the image's own outer edge get
                // the anti-aliasing margin; inner sides meet their
                // neighbours exactly. Texture coordinates in the margin
                // are held to this piece's own region, so nothing beside
                // it in an atlas shows through.
                if col == 0 {
                    prim.flags |= FLAG_PAD_LEFT;
                }
                if col == 2 {
                    prim.flags |= FLAG_PAD_RIGHT;
                }
                if row == 0 {
                    prim.flags |= FLAG_PAD_TOP;
                }
                if row == 2 {
                    prim.flags |= FLAG_PAD_BOTTOM;
                }
                prim.rect = [x0, y0, x1, y1];
                prim.uv = [u0, v0, u1, v1];
                // The whole destination's box, seen from this piece's centre.
                prim.shape0 = [
                    half[0],
                    half[1],
                    -f32::midpoint(x0, x1),
                    -f32::midpoint(y0, y1),
                ];
                prim.shape1 = radii;
                self.push(&prim, &Paint::Solid(options.tint));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_fill_of_an_empty_rectangle_draws_nothing() {
        let image = ImageId {
            index: 0,
            generation: 0,
            premultiplied: false,
        };
        let options = ImageOptions::default();
        let method = FillMethod::Horizontal { from_right: false };
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        for empty in [
            Rect::from_xywh(8.0, 8.0, 0.0, 20.0),
            Rect::from_xywh(8.0, 8.0, 20.0, 0.0),
        ] {
            canvas.image_filled(image, empty, method, 0.5, &options);
        }
        assert_eq!(canvas.stats().primitives, 0);
        assert_eq!(canvas.instance_bytes(), []);
        // The same fill of a real rectangle is one instance.
        canvas.image_filled(
            image,
            Rect::from_xywh(8.0, 8.0, 20.0, 20.0),
            method,
            0.5,
            &options,
        );
        assert_eq!(canvas.stats().primitives, 1);
    }
}
