//! A CPU reference rasteriser for interface draw lists.
//!
//! It draws everything a [`DrawList`] can say — rounded plates with
//! gradients, borders and soft shadows, images with nine-slicing, fill
//! amounts and masks, text in the built-in face, nested rounded clips
//! and affine transforms — into a linear-light buffer, with no device.
//! It exists so an interface can be looked at headless (thumbnails,
//! tests, tools) and as the picture every GPU path is compared with.
//!
//! Shapes are evaluated per pixel from signed distances, so edges are
//! anti-aliased over one pixel at any scale or rotation. Blending is
//! premultiplied source-over in linear light; the buffer is encoded to
//! sRGB bytes on the way out.

// A rasteriser is arithmetic on short-named coordinates in long shading
// closures; these pedantic lints object to that shape, not to a fault.
#![allow(
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::similar_names
)]

use std::collections::BTreeMap;

use renew_ui::kit::{
    Border, Color, Corners, DrawCmd, DrawList, Fill, Fixed, Image, ImageFill, ImageId, ImageMask,
    Rect, Shadow,
};

use crate::atlas;
use crate::fonts::Fonts;
use crate::glyphs;

/// Pixels per em the built-in face was baked at.
const BAKED_EM: f32 = 13.0;

/// The most coverage the glyph cache keeps before it is emptied. Text
/// sizes are a caller's number: a few enormous glyphs must not be able
/// to hold more than this.
const GLYPH_CACHE_BYTES: usize = 64 << 20;

/// A registered texture: sRGB bytes with straight alpha.
#[derive(Debug)]
struct Texture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// An affine map `[a, b, c, d, tx, ty]`.
type Affine = [f32; 6];

const IDENTITY: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn apply(m: &Affine, x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// `a * b`: `b` applies first.
fn concat(a: &Affine, b: &Affine) -> Affine {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn invert(m: &Affine) -> Affine {
    let det = m[0] * m[3] - m[2] * m[1];
    if det.abs() < 1e-12 {
        return IDENTITY;
    }
    let inv = 1.0 / det;
    let a = m[3] * inv;
    let b = -m[1] * inv;
    let c = -m[2] * inv;
    let d = m[0] * inv;
    [a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])]
}

#[allow(
    clippy::cast_precision_loss,
    reason = "screen coordinates are far inside an f32's exact range"
)]
fn fx(value: Fixed) -> f32 {
    value.to_bits() as f32 / 65536.0
}

fn rect_of(rect: Rect) -> [f32; 4] {
    [fx(rect.x), fx(rect.y), fx(rect.width), fx(rect.height)]
}

fn radii_of(corners: Corners, rect: [f32; 4]) -> [f32; 4] {
    let limit = (rect[2].min(rect[3]) * 0.5).max(0.0);
    [
        fx(corners.top_left).clamp(0.0, limit),
        fx(corners.top_right).clamp(0.0, limit),
        fx(corners.bottom_right).clamp(0.0, limit),
        fx(corners.bottom_left).clamp(0.0, limit),
    ]
}

/// Linear premultiplied RGBA from an authored colour.
fn linear(color: Color) -> [f32; 4] {
    let alpha = f32::from(color.a) / 255.0;
    [
        renew_rhi::srgb::decode(color.r) * alpha,
        renew_rhi::srgb::decode(color.g) * alpha,
        renew_rhi::srgb::decode(color.b) * alpha,
        alpha,
    ]
}

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

/// Signed distance from `(x, y)` to a rounded rectangle: negative
/// inside. Radii run top-left, top-right, bottom-right, bottom-left.
fn rounded_distance(rect: [f32; 4], radii: [f32; 4], x: f32, y: f32) -> f32 {
    let half_w = rect[2] * 0.5;
    let half_h = rect[3] * 0.5;
    let px = x - (rect[0] + half_w);
    let py = y - (rect[1] + half_h);
    let radius = match (px >= 0.0, py >= 0.0) {
        (false, false) => radii[0],
        (true, false) => radii[1],
        (true, true) => radii[2],
        (false, true) => radii[3],
    };
    let qx = px.abs() - half_w + radius;
    let qy = py.abs() - half_h + radius;
    let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

/// Coverage of a shape edge at signed distance `d`, one pixel wide.
fn coverage(distance: f32, unit: f32) -> f32 {
    (0.5 - distance / unit).clamp(0.0, 1.0)
}

/// One entry of the clip stack: a rounded rectangle in the space it
/// was pushed in.
#[derive(Clone, Copy, Debug)]
struct Clip {
    rect: [f32; 4],
    radii: [f32; 4],
    inverse: Affine,
    unit: f32,
    /// Device-space bounds, for culling: left, top, right, bottom.
    bounds: [f32; 4],
}

/// A CPU surface an interface draw list can be rendered into.
#[derive(Debug)]
pub struct SoftwareSurface {
    width: u32,
    height: u32,
    /// Linear, premultiplied.
    pixels: Vec<[f32; 4]>,
    textures: BTreeMap<u32, Texture>,
    strip: Vec<u8>,
    clips: Vec<Clip>,
    transforms: Vec<Affine>,
    fonts: Fonts,
    rasterizer: renew_font::Rasterizer,
    outline: renew_font::Outline,
    /// Rasterised glyphs by (face, glyph, size bits, sub-pixel bin).
    glyph_cache: BTreeMap<(u16, u16, u32, u8), renew_font::GlyphBitmap>,
    /// Bytes of coverage the cache holds; it is emptied past
    /// [`GLYPH_CACHE_BYTES`].
    glyph_bytes: usize,
}

impl SoftwareSurface {
    /// The longest side a surface may have. Larger requests are clamped:
    /// a reference rasteriser has no use for a surface it would take
    /// gigabytes to hold.
    pub const MAX_SIDE: u32 = 8192;

    /// A transparent surface of `width` by `height` pixels, each clamped
    /// to [`Self::MAX_SIDE`]. A zero size is an empty surface that
    /// draws nothing.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width.min(Self::MAX_SIDE), height.min(Self::MAX_SIDE));
        Self {
            width,
            height,
            pixels: vec![[0.0; 4]; (width as usize) * (height as usize)],
            textures: BTreeMap::new(),
            strip: atlas::pixels(),
            clips: Vec::new(),
            transforms: Vec::new(),
            fonts: Fonts::new(),
            rasterizer: renew_font::Rasterizer::new(),
            outline: renew_font::Outline::new(),
            glyph_cache: BTreeMap::new(),
            glyph_bytes: 0,
        }
    }

    /// Give the surface the faces text is drawn with: the same set
    /// layout measured with. Ids without a face draw in the baked face.
    pub fn set_fonts(&mut self, fonts: Fonts) {
        self.fonts = fonts;
        self.glyph_cache.clear();
        self.glyph_bytes = 0;
    }

    /// The faces text is drawn with.
    #[must_use]
    pub fn fonts(&self) -> &Fonts {
        &self.fonts
    }

    /// The surface size in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Fill the whole surface with one colour.
    pub fn clear(&mut self, color: Color) {
        self.pixels.fill(linear(color));
    }

    /// Fill the surface with a vertical gradient: a stand-in for a
    /// game scene behind a HUD.
    pub fn clear_gradient(&mut self, top: Color, bottom: Color) {
        let (top, bottom) = (linear(top), linear(bottom));
        let rows = self.height.max(2) - 1;
        for y in 0..self.height {
            #[allow(clippy::cast_precision_loss, reason = "row counts are small")]
            let t = y as f32 / rows as f32;
            let color = mix(top, bottom, t);
            let start = (y as usize) * (self.width as usize);
            self.pixels[start..start + self.width as usize].fill(color);
        }
    }

    /// Register the pixels of an image id: `width * height * 4` sRGB
    /// bytes with straight alpha, rows top to bottom. A wrong length is
    /// ignored and the id keeps drawing as flat white.
    pub fn set_image(&mut self, id: ImageId, width: u32, height: u32, rgba: Vec<u8>) {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|texels| texels.checked_mul(4));
        if width > 0 && height > 0 && expected == Some(rgba.len()) {
            self.textures.insert(
                id.0,
                Texture {
                    width,
                    height,
                    rgba,
                },
            );
        }
    }

    /// The surface as sRGB bytes with straight alpha, rows top to
    /// bottom: what a PNG encoder wants.
    #[must_use]
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len() * 4);
        for pixel in &self.pixels {
            let alpha = pixel[3].clamp(0.0, 1.0);
            let unmultiply = if alpha > 1e-5 { 1.0 / alpha } else { 0.0 };
            bytes.push(renew_rhi::srgb::encode_u8(
                (pixel[0] * unmultiply).clamp(0.0, 1.0),
            ));
            bytes.push(renew_rhi::srgb::encode_u8(
                (pixel[1] * unmultiply).clamp(0.0, 1.0),
            ));
            bytes.push(renew_rhi::srgb::encode_u8(
                (pixel[2] * unmultiply).clamp(0.0, 1.0),
            ));
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to the byte range on the line before"
            )]
            bytes.push((alpha * 255.0).round() as u8);
        }
        bytes
    }

    /// Draw a list over what the surface holds. Custom-draw commands
    /// are skipped: the game's own pictures are the game's to draw.
    pub fn render(&mut self, list: &DrawList) {
        self.clips.clear();
        self.transforms.clear();
        for command in &list.commands {
            match command {
                DrawCmd::Plate {
                    rect,
                    radius,
                    fill,
                    border,
                    shadow,
                } => self.plate(*rect, *radius, *fill, *border, *shadow),
                DrawCmd::Image {
                    rect,
                    radius,
                    image,
                    scale,
                } => self.image(*rect, *radius, image, fx(*scale)),
                DrawCmd::Text {
                    x,
                    y,
                    text,
                    font,
                    size,
                    color,
                    bold,
                    halo,
                } => {
                    let run = list.text_of(text);
                    let (x, y, size) = (fx(*x), fx(*y), fx(*size));
                    if halo.a != 0 {
                        for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                            self.text_run(x + dx, y + dy, run, font.0, size, *halo);
                        }
                    }
                    self.text_run(x, y, run, font.0, size, *color);
                    if *bold {
                        // No bold face is assumed: the run is struck twice,
                        // a fraction of a pixel apart.
                        self.text_run(x + (size / 22.0).max(0.5), y, run, font.0, size, *color);
                    }
                }
                DrawCmd::PushClip { rect, radius } => {
                    let rect = rect_of(*rect);
                    let transform = self.transform();
                    let bounds = self.device_bounds(rect, 0.0);
                    self.clips.push(Clip {
                        rect,
                        radii: radii_of(*radius, rect),
                        inverse: invert(&transform),
                        unit: unit_of(&transform),
                        bounds,
                    });
                }
                DrawCmd::PopClip => {
                    self.clips.pop();
                }
                DrawCmd::PushTransform { matrix } => {
                    let local = matrix.map(fx);
                    let combined = concat(&self.transform(), &local);
                    self.transforms.push(combined);
                }
                DrawCmd::PopTransform => {
                    self.transforms.pop();
                }
                DrawCmd::Custom { .. } => {}
            }
        }
    }

    fn transform(&self) -> Affine {
        self.transforms.last().copied().unwrap_or(IDENTITY)
    }

    /// The device-space bounding box of a local rectangle grown by
    /// `margin`, cut to the surface and to every clip.
    fn device_bounds(&self, rect: [f32; 4], margin: f32) -> [f32; 4] {
        let transform = self.transform();
        let corners = [
            (rect[0] - margin, rect[1] - margin),
            (rect[0] + rect[2] + margin, rect[1] - margin),
            (rect[0] + rect[2] + margin, rect[1] + rect[3] + margin),
            (rect[0] - margin, rect[1] + rect[3] + margin),
        ];
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (x, y) in corners {
            let (dx, dy) = apply(&transform, x, y);
            bounds[0] = bounds[0].min(dx);
            bounds[1] = bounds[1].min(dy);
            bounds[2] = bounds[2].max(dx);
            bounds[3] = bounds[3].max(dy);
        }
        #[allow(clippy::cast_precision_loss, reason = "surface sizes are small")]
        let surface = [0.0, 0.0, self.width as f32, self.height as f32];
        bounds = [
            bounds[0].max(surface[0]),
            bounds[1].max(surface[1]),
            bounds[2].min(surface[2]),
            bounds[3].min(surface[3]),
        ];
        for clip in &self.clips {
            bounds = [
                bounds[0].max(clip.bounds[0]),
                bounds[1].max(clip.bounds[1]),
                bounds[2].min(clip.bounds[2]),
                bounds[3].min(clip.bounds[3]),
            ];
        }
        bounds
    }

    /// Run `shade` for every pixel centre inside `bounds`, blending the
    /// premultiplied colour it answers, attenuated by the clip stack.
    /// `shade` is given the pixel centre in local space.
    fn fill_pixels(&mut self, bounds: [f32; 4], shade: impl Fn(f32, f32) -> [f32; 4]) {
        if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
            return;
        }
        let inverse = invert(&self.transform());
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bounds were cut to the surface, so they are small and non-negative"
        )]
        let (x0, y0, x1, y1) = (
            bounds[0].floor() as u32,
            bounds[1].floor() as u32,
            (bounds[2].ceil() as u32).min(self.width),
            (bounds[3].ceil() as u32).min(self.height),
        );
        for py in y0..y1 {
            for px in x0..x1 {
                #[allow(clippy::cast_precision_loss, reason = "pixel coordinates are small")]
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let (lx, ly) = apply(&inverse, cx, cy);
                let mut color = shade(lx, ly);
                if color[3] <= 0.0 {
                    continue;
                }
                let mut visible = 1.0f32;
                for clip in &self.clips {
                    let (qx, qy) = apply(&clip.inverse, cx, cy);
                    visible *= coverage(rounded_distance(clip.rect, clip.radii, qx, qy), clip.unit);
                    if visible <= 0.0 {
                        break;
                    }
                }
                if visible <= 0.0 {
                    continue;
                }
                if visible < 1.0 {
                    color = color.map(|channel| channel * visible);
                }
                let at = (py as usize) * (self.width as usize) + px as usize;
                let under = self.pixels[at];
                let keep = 1.0 - color[3];
                self.pixels[at] = [
                    color[0] + under[0] * keep,
                    color[1] + under[1] * keep,
                    color[2] + under[2] * keep,
                    color[3] + under[3] * keep,
                ];
            }
        }
    }

    fn plate(&mut self, rect: Rect, radius: Corners, fill: Fill, border: Border, shadow: Shadow) {
        let rect = rect_of(rect);
        if rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        let radii = radii_of(radius, rect);
        let unit = unit_of(&self.transform());

        if shadow.color.a != 0 {
            let spread = fx(shadow.spread);
            let blur = fx(shadow.blur).max(0.0);
            let grown = [
                rect[0] + fx(shadow.dx) - spread,
                rect[1] + fx(shadow.dy) - spread,
                rect[2] + spread * 2.0,
                rect[3] + spread * 2.0,
            ];
            let grown_radii = radii.map(|r| (r + spread).max(0.0));
            let color = linear(shadow.color);
            let bounds = self.device_bounds(grown, blur + 1.0);
            self.fill_pixels(bounds, |x, y| {
                let distance = rounded_distance(grown, grown_radii, x, y);
                let alpha = if blur <= unit {
                    coverage(distance, unit)
                } else {
                    // A smooth falloff across the blur band, standing in
                    // for a Gaussian of that radius.
                    let t = (0.5 - distance / (2.0 * blur)).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                };
                color.map(|channel| channel * alpha)
            });
        }

        let border_width = fx(border.width).max(0.0);
        let border_color = if border.color.a != 0 && border_width > 0.0 {
            Some(linear(border.color))
        } else {
            None
        };
        if !fill.is_visible() && border_color.is_none() {
            return;
        }
        let paint = Paint::new(fill, rect);
        let bounds = self.device_bounds(rect, 1.0);
        self.fill_pixels(bounds, |x, y| {
            let distance = rounded_distance(rect, radii, x, y);
            let inside = coverage(distance, unit);
            if inside <= 0.0 {
                return [0.0; 4];
            }
            let mut color = paint.at(x, y);
            if let Some(border) = border_color {
                let ring = 1.0 - coverage(distance + border_width, unit);
                let keep = 1.0 - border[3] * ring;
                color = [
                    border[0] * ring + color[0] * keep,
                    border[1] * ring + color[1] * keep,
                    border[2] * ring + color[2] * keep,
                    border[3] * ring + color[3] * keep,
                ];
            }
            color.map(|channel| channel * inside)
        });
    }

    fn image(&mut self, rect: Rect, radius: Corners, image: &Image, scale: f32) {
        let rect = rect_of(rect);
        if rect[2] <= 0.0 || rect[3] <= 0.0 || image.tint.a == 0 {
            return;
        }
        let radii = radii_of(radius, rect);
        let unit = unit_of(&self.transform());
        // The tint as straight linear colour and its own coverage: a
        // sampled texel is premultiplied already, so the two multiply
        // channel by channel without counting any alpha twice.
        let tint_alpha = f32::from(image.tint.a) / 255.0;
        let tint = [
            renew_rhi::srgb::decode(image.tint.r),
            renew_rhi::srgb::decode(image.tint.g),
            renew_rhi::srgb::decode(image.tint.b),
        ];
        let center = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        let half = (rect[2] * 0.5, rect[3] * 0.5);
        let mask = image.mask;
        let fill = image.fill;
        let texture = self.textures.remove(&image.id.0);
        let source = image.source.map(fx);
        let slice = image.slice.map(|edges| {
            [
                fx(edges.left),
                fx(edges.top),
                fx(edges.right),
                fx(edges.bottom),
            ]
        });
        let bounds = self.device_bounds(rect, 1.0);
        {
            let texture = texture.as_ref();
            let shape = |x: f32, y: f32| -> f32 {
                let distance = match mask {
                    ImageMask::Box => rounded_distance(rect, radii, x, y),
                    ImageMask::Ellipse | ImageMask::Ring(_) => {
                        let nx = (x - center.0) / half.0.max(1e-3);
                        let ny = (y - center.1) / half.1.max(1e-3);
                        let outer = ((nx * nx + ny * ny).sqrt() - 1.0) * half.0.min(half.1);
                        match mask {
                            ImageMask::Ring(thickness) => {
                                outer.max(-(outer + fx(thickness) * scale))
                            }
                            _ => outer,
                        }
                    }
                };
                let mut inside = coverage(distance, unit);
                if inside <= 0.0 {
                    return 0.0;
                }
                inside *= match fill {
                    ImageFill::Full => 1.0,
                    ImageFill::Horizontal { amount, from_right } => {
                        let edge = rect[2] * fx(amount).clamp(0.0, 1.0);
                        let along = if from_right {
                            rect[0] + rect[2] - x
                        } else {
                            x - rect[0]
                        };
                        coverage(along - edge, unit)
                    }
                    ImageFill::Vertical { amount, from_top } => {
                        let edge = rect[3] * fx(amount).clamp(0.0, 1.0);
                        let along = if from_top {
                            y - rect[1]
                        } else {
                            rect[1] + rect[3] - y
                        };
                        coverage(along - edge, unit)
                    }
                    ImageFill::Radial {
                        amount,
                        start,
                        clockwise,
                    } => {
                        let amount = fx(amount).clamp(0.0, 1.0);
                        if amount >= 1.0 {
                            1.0
                        } else {
                            // Turns clockwise from straight up.
                            let turns =
                                (x - center.0).atan2(-(y - center.1)) / core::f32::consts::TAU;
                            #[allow(clippy::cast_precision_loss, reason = "a turn fraction")]
                            let from = start.to_bits() as f32 / 4_294_967_296.0;
                            let swept = if clockwise {
                                turns - from
                            } else {
                                from - turns
                            };
                            let swept = swept - swept.floor();
                            // Soften the two straight edges by a pixel
                            // of arc at this radius.
                            let reach = ((x - center.0).powi(2) + (y - center.1).powi(2))
                                .sqrt()
                                .max(1.0);
                            let pixel = unit / (reach * core::f32::consts::TAU);
                            let leading = ((amount - swept) / pixel + 0.5).clamp(0.0, 1.0);
                            let trailing = if swept > 1.0 - pixel { 0.0 } else { 1.0 };
                            leading * trailing
                        }
                    }
                };
                inside
            };
            let sample = |x: f32, y: f32| -> [f32; 4] {
                let Some(texture) = texture else {
                    return [
                        tint[0] * tint_alpha,
                        tint[1] * tint_alpha,
                        tint[2] * tint_alpha,
                        tint_alpha,
                    ];
                };
                #[allow(clippy::cast_precision_loss, reason = "texture sizes are small")]
                let (tw, th) = (texture.width as f32, texture.height as f32);
                let region = if source[2] > 0.0 && source[3] > 0.0 {
                    source
                } else {
                    [0.0, 0.0, tw, th]
                };
                let axis =
                    |at: f32, extent: f32, start: f32, size: f32, low: f32, high: f32| -> f32 {
                        // Nine-slice: the two borders keep their size on
                        // screen and the middle stretches between them.
                        let (low_px, high_px) = (low * scale, high * scale);
                        if low + high > 0.0 && extent > low_px + high_px {
                            if at < low_px {
                                start + at / scale
                            } else if at > extent - high_px {
                                start + size - (extent - at) / scale
                            } else {
                                let middle = (extent - low_px - high_px).max(1e-3);
                                start + low + (at - low_px) / middle * (size - low - high)
                            }
                        } else {
                            start + at / extent * size
                        }
                    };
                let borders = slice.unwrap_or([0.0; 4]);
                let u = axis(
                    x - rect[0],
                    rect[2],
                    region[0],
                    region[2],
                    borders[0],
                    borders[2],
                );
                let v = axis(
                    y - rect[1],
                    rect[3],
                    region[1],
                    region[3],
                    borders[1],
                    borders[3],
                );
                let texel = bilinear(texture, u, v);
                [
                    texel[0] * tint[0] * tint_alpha,
                    texel[1] * tint[1] * tint_alpha,
                    texel[2] * tint[2] * tint_alpha,
                    texel[3] * tint_alpha,
                ]
            };
            self.fill_pixels(bounds, |x, y| {
                let inside = shape(x, y);
                if inside <= 0.0 {
                    return [0.0; 4];
                }
                sample(x, y).map(|channel| channel * inside)
            });
        }
        if let Some(texture) = texture {
            self.textures.insert(image.id.0, texture);
        }
    }

    /// Draw one run of text: with the face registered for `font`, or
    /// with the baked face when there is none.
    fn text_run(&mut self, x: f32, y: f32, text: &str, font: u16, size: f32, color: Color) {
        if color.a == 0 || size <= 0.0 {
            return;
        }
        let fonts = core::mem::take(&mut self.fonts);
        if let Some(face) = fonts.face(renew_ui::kit::FontId(font)) {
            self.outlined_text(face, x, y, text, font, size, color);
        } else {
            self.text(x, y, text, size, color);
        }
        self.fonts = fonts;
    }

    /// Draw one run from a face's outlines. Each glyph is rasterised
    /// once per size and sub-pixel position and kept.
    fn outlined_text(
        &mut self,
        face: &renew_font::Face,
        x: f32,
        y: f32,
        text: &str,
        font: u16,
        size: f32,
        color: Color,
    ) {
        const BINS: f32 = 4.0;
        let ink = linear(color);
        let scale = face.scale(size);
        let baseline = (y + face.line_metrics(size).ascent).round();
        let mut pen = x;
        let mut previous: Option<renew_font::GlyphId> = None;
        for character in text.chars() {
            let glyph = Fonts::glyph(face, character);
            if let Some(left) = previous {
                pen += face.kerning(left, glyph) * scale;
            }
            previous = Some(glyph);
            let whole = pen.floor();
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a fraction in [0, 1) times four"
            )]
            let bin = (((pen - whole) * BINS).floor() as u8).min(3);
            let key = (font, glyph.0, size.to_bits(), bin);
            if !self.glyph_cache.contains_key(&key) {
                if self.glyph_cache.len() > 8192 || self.glyph_bytes > GLYPH_CACHE_BYTES {
                    self.glyph_cache.clear();
                    self.glyph_bytes = 0;
                }
                let mut bitmap = renew_font::GlyphBitmap::new();
                if face.outline(glyph, &mut self.outline).is_ok() {
                    self.rasterizer.rasterize(
                        &self.outline,
                        scale,
                        f32::from(bin) / BINS,
                        0.0,
                        &mut bitmap,
                    );
                }
                self.glyph_bytes = self.glyph_bytes.saturating_add(bitmap.data.len());
                self.glyph_cache.insert(key, bitmap);
            }
            if let Some(bitmap) = self.glyph_cache.remove(&key) {
                if !bitmap.is_empty() {
                    #[allow(clippy::cast_precision_loss, reason = "glyph bitmaps are small")]
                    let quad = [
                        whole + bitmap.left as f32,
                        baseline - bitmap.top as f32,
                        bitmap.width as f32,
                        bitmap.height as f32,
                    ];
                    let bounds = self.device_bounds(quad, 1.0);
                    let (width, height) = (i64::from(bitmap.width), i64::from(bitmap.height));
                    let data = &bitmap.data;
                    let alpha_at = |tx: i64, ty: i64| -> f32 {
                        if tx < 0 || ty < 0 || tx >= width || ty >= height {
                            return 0.0;
                        }
                        #[allow(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "bounds-checked against the bitmap on the line above"
                        )]
                        let at = (ty * width + tx) as usize;
                        data.get(at).map_or(0.0, |byte| f32::from(*byte) / 255.0)
                    };
                    self.fill_pixels(bounds, |px, py| {
                        // Texel centres sit on pixel centres when nothing
                        // is transformed, so the sample is then exact.
                        let u = px - quad[0] - 0.5;
                        let v = py - quad[1] - 0.5;
                        let (u0, v0) = (u.floor(), v.floor());
                        let (fu, fv) = (u - u0, v - v0);
                        #[allow(
                            clippy::cast_possible_truncation,
                            reason = "texel indices are tiny"
                        )]
                        let (iu, iv) = (u0 as i64, v0 as i64);
                        let top = alpha_at(iu, iv) * (1.0 - fu) + alpha_at(iu + 1, iv) * fu;
                        let bottom =
                            alpha_at(iu, iv + 1) * (1.0 - fu) + alpha_at(iu + 1, iv + 1) * fu;
                        let alpha = top * (1.0 - fv) + bottom * fv;
                        ink.map(|channel| channel * alpha)
                    });
                }
                self.glyph_cache.insert(key, bitmap);
            }
            pen += face.advance(glyph) * scale;
        }
    }

    /// Draw one run of the built-in face. `(x, y)` is the top-left of
    /// the line box; `size` is pixels per em.
    fn text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Color) {
        if color.a == 0 || size <= 0.0 {
            return;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "glyph metrics are tens of texels"
        )]
        let wide = |value: u32| value as f32;
        let zoom = size / BAKED_EM;
        let ink = linear(color);
        let strip = core::mem::take(&mut self.strip);
        let strip_width = atlas::WIDTH as usize;
        let mut pen = x;
        for character in text.chars() {
            let (glyph, region) = atlas::glyph_of(character);
            let quad = [
                pen - wide(glyphs::BEARING) * zoom,
                y,
                wide(region.width) * zoom,
                wide(region.height) * zoom,
            ];
            let bounds = self.device_bounds(quad, 1.0);
            let alpha_at = |tx: i64, ty: i64| -> f32 {
                if tx < 0
                    || ty < 0
                    || tx >= i64::from(region.width)
                    || ty >= i64::from(region.height)
                {
                    return 0.0;
                }
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "bounds-checked against the glyph region on the line above"
                )]
                let at = (region.y as usize + ty as usize) * strip_width
                    + region.x as usize
                    + tx as usize;
                strip
                    .get(at * 4 + 3)
                    .map_or(0.0, |byte| f32::from(*byte) / 255.0)
            };
            self.fill_pixels(bounds, |px, py| {
                let u = (px - quad[0]) / zoom - 0.5;
                let v = (py - quad[1]) / zoom - 0.5;
                let (u0, v0) = (u.floor(), v.floor());
                let (fu, fv) = (u - u0, v - v0);
                #[allow(clippy::cast_possible_truncation, reason = "texel indices are tiny")]
                let (iu, iv) = (u0 as i64, v0 as i64);
                let top = alpha_at(iu, iv) * (1.0 - fu) + alpha_at(iu + 1, iv) * fu;
                let bottom = alpha_at(iu, iv + 1) * (1.0 - fu) + alpha_at(iu + 1, iv + 1) * fu;
                let alpha = top * (1.0 - fv) + bottom * fv;
                ink.map(|channel| channel * alpha)
            });
            pen += wide(glyph.advance) * zoom;
        }
        self.strip = strip;
    }
}

/// Local units covered by one device pixel under `transform`.
fn unit_of(transform: &Affine) -> f32 {
    let det = (transform[0] * transform[3] - transform[2] * transform[1]).abs();
    if det < 1e-12 { 1.0 } else { 1.0 / det.sqrt() }
}

/// A fill resolved against its box.
enum Paint {
    None,
    Solid([f32; 4]),
    Linear {
        from: [f32; 4],
        to: [f32; 4],
        origin: (f32, f32),
        direction: (f32, f32),
        length: f32,
    },
}

impl Paint {
    fn new(fill: Fill, rect: [f32; 4]) -> Self {
        match fill {
            Fill::None => Self::None,
            Fill::Solid(color) => Self::Solid(linear(color)),
            Fill::Linear { from, to, angle } => {
                // Angle zero runs top to bottom; a quarter turn, left to
                // right.
                #[allow(clippy::cast_precision_loss, reason = "a turn fraction")]
                let radians = angle.to_bits() as f32 / 4_294_967_296.0 * core::f32::consts::TAU;
                let direction = (radians.sin(), radians.cos());
                let length = (direction.0.abs() * rect[2] + direction.1.abs() * rect[3]).max(1e-3);
                Self::Linear {
                    from: linear(from),
                    to: linear(to),
                    origin: (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5),
                    direction,
                    length,
                }
            }
        }
    }

    fn at(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Self::None => [0.0; 4],
            Self::Solid(color) => *color,
            Self::Linear {
                from,
                to,
                origin,
                direction,
                length,
            } => {
                let along =
                    ((x - origin.0) * direction.0 + (y - origin.1) * direction.1) / length + 0.5;
                mix(*from, *to, along.clamp(0.0, 1.0))
            }
        }
    }
}

/// A bilinear sample of a texture at texel coordinates, as linear
/// premultiplied RGBA. Coordinates clamp at the edges.
fn bilinear(texture: &Texture, u: f32, v: f32) -> [f32; 4] {
    let fetch = |x: i64, y: i64| -> [f32; 4] {
        let x = x.clamp(0, i64::from(texture.width) - 1);
        let y = y.clamp(0, i64::from(texture.height) - 1);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped into the texture on the lines above"
        )]
        let at = ((y as usize) * (texture.width as usize) + x as usize) * 4;
        texture.rgba.get(at..at + 4).map_or([0.0; 4], |texel| {
            linear(Color::rgba(texel[0], texel[1], texel[2], texel[3]))
        })
    };
    let (u, v) = (u - 0.5, v - 0.5);
    let (u0, v0) = (u.floor(), v.floor());
    let (fu, fv) = (u - u0, v - v0);
    #[allow(clippy::cast_possible_truncation, reason = "texel indices are small")]
    let (iu, iv) = (u0 as i64, v0 as i64);
    let top = mix(fetch(iu, iv), fetch(iu + 1, iv), fu);
    let bottom = mix(fetch(iu, iv + 1), fetch(iu + 1, iv + 1), fu);
    mix(top, bottom, fv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_ui::kit::{BakedMetrics, Interface, Layout, Prop, px};

    #[test]
    fn a_plate_lands_where_layout_put_it() {
        let mut ui = Interface::new();
        ui.set_viewport(64, 48);
        let root = ui.root();
        let plate = ui.add_layout(root, Layout::default().sized(20, 10));
        ui.set_props(
            plate,
            &[
                Prop::Background(Fill::Solid(Color::rgb(255, 0, 0))),
                Prop::Height(px(10)),
            ],
        );
        let layout = ui.layout_mut(root).expect("the root has a layout");
        layout.padding = renew_ui::Edges::all(Fixed::from_int(4));
        layout.align = renew_ui::kit::AlignItems::Start;
        ui.update(Fixed::ZERO, &BakedMetrics);
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        let mut surface = SoftwareSurface::new(64, 48);
        surface.clear(Color::BLACK);
        surface.render(&list);
        let bytes = surface.to_rgba8();
        let at = |x: usize, y: usize| &bytes[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        assert_eq!(at(4, 4), [255, 0, 0, 255], "the plate's first pixel");
        assert_eq!(at(23, 13), [255, 0, 0, 255], "its last");
        assert_eq!(at(24, 4), [0, 0, 0, 255], "one past its right edge");
        assert_eq!(at(3, 4), [0, 0, 0, 255], "one before its left edge");
    }

    /// Sizes and draw lists made of extreme numbers are answered in
    /// bounded memory and time, with no panic.
    #[test]
    fn hostile_sizes_and_lists_are_survived() {
        use renew_ui::kit::{Angle, Border, FontId, ImageMask};
        assert_eq!(SoftwareSurface::new(0, 0).to_rgba8().len(), 0);
        let huge = SoftwareSurface::new(u32::MAX, 1);
        assert_eq!(huge.size(), (SoftwareSurface::MAX_SIDE, 1));
        let mut surface = SoftwareSurface::new(48, 32);
        surface.clear_gradient(Color::WHITE, Color::BLACK);
        // A pixel buffer of the wrong length is refused, not indexed.
        surface.set_image(ImageId(4), u32::MAX, u32::MAX, vec![0; 16]);
        surface.set_image(ImageId(5), 2, 2, vec![255; 16]);
        let extremes = [
            Fixed::MIN,
            Fixed::MAX,
            Fixed::ZERO,
            -Fixed::ONE,
            Fixed::from_int(9),
        ];
        let mut list = DrawList::default();
        list.text.push_str("text \u{1f600} \u{e9}");
        for &a in &extremes {
            for &b in &extremes {
                let rect = Rect::new(a, b, b, a);
                list.commands.push(DrawCmd::PushTransform {
                    matrix: [a, b, b, a, a, b],
                });
                list.commands.push(DrawCmd::PushClip {
                    rect,
                    radius: Corners::all(a),
                });
                list.commands.push(DrawCmd::Plate {
                    rect,
                    radius: Corners::all(b),
                    fill: Fill::Linear {
                        from: Color::WHITE,
                        to: Color::BLACK,
                        angle: Angle::from_bits(12_345),
                    },
                    border: Border {
                        width: a,
                        color: Color::WHITE,
                    },
                    shadow: Shadow {
                        dx: a,
                        dy: b,
                        blur: a,
                        spread: b,
                        color: Color::WHITE,
                    },
                });
                for id in [ImageId::WHITE, ImageId(5), ImageId(77)] {
                    list.commands.push(DrawCmd::Image {
                        rect,
                        radius: Corners::all(a),
                        image: Image {
                            source: [a, b, b, a],
                            slice: Some(renew_ui::Edges::all(a)),
                            ..Image::new(id, 2, 2).masked(ImageMask::Ring(a)).filled(
                                ImageFill::Radial {
                                    amount: b,
                                    start: Angle::ZERO,
                                    clockwise: false,
                                },
                            )
                        },
                        scale: b,
                    });
                }
                for (text, size) in [(0..u32::MAX, a), (0..5, Fixed::from_int(13))] {
                    list.commands.push(DrawCmd::Text {
                        x: a,
                        y: b,
                        text,
                        font: FontId(9),
                        size,
                        color: Color::WHITE,
                        bold: true,
                        halo: Color::WHITE,
                    });
                }
            }
        }
        for _ in 0..80 {
            list.commands.push(DrawCmd::PopClip);
            list.commands.push(DrawCmd::PopTransform);
        }
        surface.render(&list);
        assert_eq!(surface.to_rgba8().len(), 48 * 32 * 4);
        // Bytes that are not a font are an error, never a crash.
        assert!(crate::Fonts::new().load(vec![0xff; 64]).is_err());
        assert!(crate::Fonts::new().load(Vec::new()).is_err());
    }

    #[test]
    fn rounded_distance_is_zero_on_the_edge_and_negative_inside() {
        let rect = [0.0, 0.0, 100.0, 40.0];
        let radii = [10.0; 4];
        assert!(rounded_distance(rect, radii, 50.0, 20.0) < 0.0);
        assert!(rounded_distance(rect, radii, 50.0, 0.0).abs() < 1e-4);
        assert!(
            rounded_distance(rect, radii, 0.0, 0.0) > 0.0,
            "the corner is cut away"
        );
    }
}
