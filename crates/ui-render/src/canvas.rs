//! Presenting an interface through the vector canvas.
//!
//! A [`DrawList`] is already everything a frame draws, in order; this
//! module replays it onto a [`Canvas`]: plates become shadowed,
//! bordered rounded rectangles with solid or gradient paint, images
//! become textured, nine-sliced or partially filled quads (flat tinted
//! shapes need no texture at all), text goes through the font library —
//! or through the baked face when the font has no real face — and
//! clips and transforms ride the canvas state stack. The canvas batches
//! the result into a handful of draws.

// One long match over the draw commands, and helpers that take a
// command's fields one by one: the shape of a replay, not a fault.
#![allow(clippy::too_many_lines, clippy::too_many_arguments)]

use std::collections::BTreeMap;

use renew_canvas::{
    Canvas, CanvasError, CanvasRenderer, CornerRadii, FillMethod, ImageOptions, ImageSource,
    Insets, LinearGradient, NineSlice, Paint, Shadow, Stroke, StrokeAlign, TextEffects,
};
use renew_math::{Affine2, Color, Rect, Vec2};
use renew_ui::kit::{self, DrawCmd, DrawList, Fill, Fixed, ImageFill, ImageMask};

use crate::atlas;
use crate::fonts::Fonts;
use crate::glyphs;

/// Pixels per em the built-in face was baked at.
const BAKED_EM: f32 = 13.0;

#[allow(
    clippy::cast_precision_loss,
    reason = "screen coordinates are far inside an f32's exact range"
)]
fn fx(value: Fixed) -> f32 {
    value.to_bits() as f32 / 65536.0
}

fn color(value: kit::Color) -> Color {
    Color::from_srgba8([value.r, value.g, value.b, value.a])
}

fn rect(value: kit::Rect) -> Rect {
    Rect::from_xywh(fx(value.x), fx(value.y), fx(value.width), fx(value.height))
}

fn radii(corners: kit::Corners, rect: kit::Rect) -> CornerRadii {
    let limit = (fx(rect.width).min(fx(rect.height)) * 0.5).max(0.0);
    CornerRadii::new(
        fx(corners.top_left).clamp(0.0, limit),
        fx(corners.top_right).clamp(0.0, limit),
        fx(corners.bottom_right).clamp(0.0, limit),
        fx(corners.bottom_left).clamp(0.0, limit),
    )
}

/// A turn fraction, clockwise from straight up, as canvas radians
/// (zero along +x, clockwise positive).
#[allow(clippy::cast_precision_loss, reason = "a turn fraction")]
fn radians_from_up(angle: kit::Angle) -> f32 {
    (angle.to_bits() as f32 / 4_294_967_296.0 - 0.25) * core::f32::consts::TAU
}

/// A texture the painter can draw an interface image with.
#[derive(Clone, Copy, Debug)]
struct Texture {
    image: renew_canvas::ImageId,
    size: Vec2,
}

/// Replays interface draw lists onto a canvas.
///
/// It holds the mapping from interface image ids to canvas images, and
/// the baked face as a canvas image for text in fonts with no real
/// face.
#[derive(Debug)]
pub struct CanvasPainter {
    textures: BTreeMap<u32, Texture>,
    baked: renew_canvas::ImageId,
}

impl CanvasPainter {
    /// A painter for one canvas renderer. Uploads the baked face.
    ///
    /// # Errors
    ///
    /// When the renderer cannot create the baked face's image.
    pub fn new(
        device: &renew_rhi::Device,
        renderer: &mut CanvasRenderer,
    ) -> Result<Self, CanvasError> {
        let pixels = atlas::pixels();
        let baked = renderer.create_image(
            device,
            &ImageSource::new(atlas::WIDTH, atlas::HEIGHT, &pixels),
        )?;
        Ok(Self {
            textures: BTreeMap::new(),
            baked,
        })
    }

    /// Say which canvas image an interface image id draws with, and
    /// its size in texels (for sub-rectangles and nine-slicing).
    pub fn set_image(
        &mut self,
        id: kit::ImageId,
        image: renew_canvas::ImageId,
        texels: (u32, u32),
    ) {
        #[allow(clippy::cast_precision_loss, reason = "texture sizes are small")]
        let size = Vec2::new(texels.0 as f32, texels.1 as f32);
        self.textures.insert(id.0, Texture { image, size });
    }

    /// Forget an interface image id; it draws as a flat tint again.
    pub fn remove_image(&mut self, id: kit::ImageId) {
        self.textures.remove(&id.0);
    }

    /// Draw `list` onto `canvas`, inside the frame the caller began.
    ///
    /// The list is in physical pixels; the canvas may be at any scale —
    /// the painter compensates, so one physical pixel of the list is
    /// one physical pixel on the target. `custom` is called for every
    /// [`DrawCmd::Custom`] with its tag and box (in the painter's
    /// physical-pixel space, already under the element's clip).
    pub fn paint(
        &self,
        list: &DrawList,
        canvas: &mut Canvas,
        fonts: &Fonts,
        custom: &mut dyn FnMut(u32, Rect, &mut Canvas),
    ) {
        let scale = canvas.scale();
        canvas.save();
        if scale > 0.0 && (scale - 1.0).abs() > f32::EPSILON {
            canvas.scale_by(Vec2::new(1.0 / scale, 1.0 / scale));
        }
        // Saves the list itself is responsible for; unbalanced pushes
        // are unwound at the end so the caller's state survives.
        let mut depth = 0u32;
        for command in &list.commands {
            match command {
                DrawCmd::Plate {
                    rect: area,
                    radius,
                    fill,
                    border,
                    shadow,
                } => Self::plate(canvas, *area, *radius, *fill, *border, *shadow),
                DrawCmd::Image {
                    rect: area,
                    radius,
                    image,
                    scale: ui_scale,
                } => self.image(canvas, *area, *radius, image, fx(*ui_scale)),
                DrawCmd::Text {
                    x,
                    y,
                    text,
                    font,
                    size,
                    color: ink,
                    bold,
                    halo,
                } => self.text(
                    canvas,
                    fonts,
                    Vec2::new(fx(*x), fx(*y)),
                    list.text_of(text),
                    *font,
                    fx(*size),
                    *ink,
                    *bold,
                    *halo,
                ),
                DrawCmd::Custom {
                    tag, rect: area, ..
                } => custom(*tag, rect(*area), canvas),
                DrawCmd::PushClip { rect: area, radius } => {
                    canvas.save();
                    depth += 1;
                    if radius.is_zero() {
                        canvas.clip_rect(rect(*area));
                    } else {
                        canvas.clip_rounded_rect(rect(*area), radii(*radius, *area));
                    }
                }
                DrawCmd::PushTransform { matrix } => {
                    canvas.save();
                    depth += 1;
                    let m = matrix.map(fx);
                    canvas.concat(Affine2::from_cols_array(&m));
                }
                DrawCmd::PopClip | DrawCmd::PopTransform => {
                    if depth > 0 {
                        canvas.restore();
                        depth -= 1;
                    }
                }
            }
        }
        for _ in 0..depth {
            canvas.restore();
        }
        canvas.restore();
    }

    fn plate(
        canvas: &mut Canvas,
        area: kit::Rect,
        radius: kit::Corners,
        fill: Fill,
        border: kit::Border,
        shadow: kit::Shadow,
    ) {
        let bounds = rect(area);
        let corners = radii(radius, area);
        if shadow.color.a != 0 {
            canvas.drop_shadow(
                bounds,
                corners,
                &Shadow::new(
                    Vec2::new(fx(shadow.dx), fx(shadow.dy)),
                    fx(shadow.blur),
                    color(shadow.color),
                )
                .spread(fx(shadow.spread)),
            );
        }
        let paint: Option<Paint> = match fill {
            Fill::None => None,
            Fill::Solid(solid) if solid.a == 0 => None,
            Fill::Solid(solid) => Some(color(solid).into()),
            Fill::Linear { from, to, angle } => {
                // Angle zero runs top to bottom; a quarter turn, left to
                // right.
                #[allow(clippy::cast_precision_loss, reason = "a turn fraction")]
                let radians = angle.to_bits() as f32 / 4_294_967_296.0 * core::f32::consts::TAU;
                let direction = Vec2::new(radians.sin(), radians.cos());
                let (width, height) = (fx(area.width), fx(area.height));
                let half = f32::midpoint(direction.x.abs() * width, direction.y.abs() * height);
                let center = Vec2::new(fx(area.x) + width * 0.5, fx(area.y) + height * 0.5);
                Some(
                    LinearGradient::new(
                        Vec2::new(center.x - direction.x * half, center.y - direction.y * half),
                        Vec2::new(center.x + direction.x * half, center.y + direction.y * half),
                        color(from),
                        color(to),
                    )
                    .into(),
                )
            }
        };
        let width = fx(border.width);
        let bordered = width > 0.0 && border.color.a != 0;
        match (paint, bordered) {
            (Some(paint), true) => {
                canvas.bordered_rect(bounds, corners, paint, width, color(border.color));
            }
            (Some(paint), false) => canvas.fill_rounded_rect(bounds, corners, paint),
            (None, true) => canvas.stroke_rounded_rect(
                bounds,
                corners,
                Stroke::new(width).align(StrokeAlign::Inside),
                color(border.color),
            ),
            (None, false) => {}
        }
    }

    fn image(
        &self,
        canvas: &mut Canvas,
        area: kit::Rect,
        radius: kit::Corners,
        image: &kit::Image,
        scale: f32,
    ) {
        if image.tint.a == 0 {
            return;
        }
        let bounds = rect(area);
        let tint = color(image.tint);
        let (width, height) = (fx(area.width), fx(area.height));
        let center = Vec2::new(fx(area.x) + width * 0.5, fx(area.y) + height * 0.5);
        let reach = width.min(height) * 0.5;
        let corners = radii(radius, area);
        let sweep = |amount: Fixed, clockwise: bool| {
            let turn = fx(amount).clamp(0.0, 1.0) * core::f32::consts::TAU;
            if clockwise { turn } else { -turn }
        };

        let Some(texture) = self.textures.get(&image.id.0) else {
            // A flat tinted shape: no texture is involved.
            match (image.mask, image.fill) {
                (ImageMask::Box, ImageFill::Full) => {
                    canvas.fill_rounded_rect(bounds, corners, tint);
                }
                (ImageMask::Box, ImageFill::Horizontal { amount, from_right }) => {
                    let shown = width * fx(amount).clamp(0.0, 1.0);
                    let x = if from_right {
                        fx(area.x) + width - shown
                    } else {
                        fx(area.x)
                    };
                    canvas.save();
                    canvas.clip_rounded_rect(bounds, corners);
                    canvas.fill_rect(Rect::from_xywh(x, fx(area.y), shown, height), tint);
                    canvas.restore();
                }
                (ImageMask::Box, ImageFill::Vertical { amount, from_top }) => {
                    let shown = height * fx(amount).clamp(0.0, 1.0);
                    let y = if from_top {
                        fx(area.y)
                    } else {
                        fx(area.y) + height - shown
                    };
                    canvas.save();
                    canvas.clip_rounded_rect(bounds, corners);
                    canvas.fill_rect(Rect::from_xywh(fx(area.x), y, width, shown), tint);
                    canvas.restore();
                }
                (
                    ImageMask::Box,
                    ImageFill::Radial {
                        amount,
                        start,
                        clockwise,
                    },
                ) => {
                    // A pie wide enough to cover the corners, cut to the
                    // box.
                    canvas.save();
                    canvas.clip_rounded_rect(bounds, corners);
                    canvas.fill_pie(
                        center,
                        (width * width + height * height).sqrt() * 0.5 + 1.0,
                        radians_from_up(start),
                        sweep(amount, clockwise),
                        tint,
                    );
                    canvas.restore();
                }
                (
                    ImageMask::Ellipse,
                    ImageFill::Radial {
                        amount,
                        start,
                        clockwise,
                    },
                ) => {
                    canvas.fill_pie(
                        center,
                        reach,
                        radians_from_up(start),
                        sweep(amount, clockwise),
                        tint,
                    );
                }
                (ImageMask::Ellipse, _) => {
                    canvas.fill_ellipse(center, Vec2::new(width * 0.5, height * 0.5), tint);
                }
                (ImageMask::Ring(thickness), fill) => {
                    let inner = (reach - fx(thickness) * scale).max(0.0);
                    let (from, turn) = match fill {
                        ImageFill::Radial {
                            amount,
                            start,
                            clockwise,
                        } => (radians_from_up(start), sweep(amount, clockwise)),
                        _ => (0.0, core::f32::consts::TAU),
                    };
                    canvas.fill_ring(center, inner, reach, from, turn, tint);
                }
            }
            return;
        };

        let source = image.source.map(fx);
        let whole = source[2] <= 0.0 || source[3] <= 0.0;
        let (region_min, region_size) = if whole {
            (Vec2::new(0.0, 0.0), texture.size)
        } else {
            (
                Vec2::new(source[0], source[1]),
                Vec2::new(source[2], source[3]),
            )
        };
        let uv = Rect::from_xywh(
            region_min.x / texture.size.x.max(1.0),
            region_min.y / texture.size.y.max(1.0),
            region_size.x / texture.size.x.max(1.0),
            region_size.y / texture.size.y.max(1.0),
        );
        let rounding = match image.mask {
            ImageMask::Box => corners,
            ImageMask::Ellipse | ImageMask::Ring(_) => CornerRadii::all(reach),
        };
        let options = ImageOptions::tinted(tint).uv(uv).radii(rounding);
        match (image.slice, image.fill) {
            (Some(edges), _) => {
                let slice = NineSlice::new(
                    region_size,
                    Insets::new(
                        fx(edges.left),
                        fx(edges.top),
                        fx(edges.right),
                        fx(edges.bottom),
                    ),
                )
                .border_scale(scale);
                canvas.nine_slice(texture.image, bounds, &slice, &options);
            }
            (None, ImageFill::Full) => canvas.image(texture.image, bounds, &options),
            (None, ImageFill::Horizontal { amount, from_right }) => canvas.image_filled(
                texture.image,
                bounds,
                FillMethod::Horizontal { from_right },
                fx(amount).clamp(0.0, 1.0),
                &options,
            ),
            (None, ImageFill::Vertical { amount, from_top }) => canvas.image_filled(
                texture.image,
                bounds,
                FillMethod::Vertical {
                    from_bottom: !from_top,
                },
                fx(amount).clamp(0.0, 1.0),
                &options,
            ),
            (
                None,
                ImageFill::Radial {
                    amount,
                    start,
                    clockwise,
                },
            ) => canvas.image_filled(
                texture.image,
                bounds,
                FillMethod::Radial {
                    start: radians_from_up(start),
                    clockwise,
                },
                fx(amount).clamp(0.0, 1.0),
                &options,
            ),
        }
    }

    fn text(
        &self,
        canvas: &mut Canvas,
        fonts: &Fonts,
        position: Vec2,
        text: &str,
        font: kit::FontId,
        size: f32,
        ink: kit::Color,
        bold: bool,
        halo: kit::Color,
    ) {
        if ink.a == 0 || size <= 0.0 || text.is_empty() {
            return;
        }
        let Some(face) = fonts.face_id(font) else {
            self.baked_text(canvas, position, text, size, ink, bold);
            return;
        };
        let paint = color(ink);
        if !bold && halo.a == 0 {
            canvas.text(fonts.library(), face, size, text, position, paint);
            return;
        }
        // A halo is an outline in its own colour; bold with no bold face
        // is an outline in the ink's colour, which thickens every stem.
        let effects = if halo.a != 0 {
            TextEffects::default().outline((size / 14.0).max(1.0), color(halo))
        } else {
            TextEffects::default().outline(size / 36.0, paint)
        };
        let style = renew_font::TextStyle::new(face, size).color(paint.to_array());
        canvas.text_with(fonts.library(), &style, text, position, &effects);
    }

    /// Text in the baked face: one alpha-masked quad per character.
    fn baked_text(
        &self,
        canvas: &mut Canvas,
        position: Vec2,
        text: &str,
        size: f32,
        ink: kit::Color,
        bold: bool,
    ) {
        #[allow(
            clippy::cast_precision_loss,
            reason = "glyph metrics are tens of texels"
        )]
        let wide = |value: u32| value as f32;
        let zoom = size / BAKED_EM;
        let (atlas_width, atlas_height) = (wide(atlas::WIDTH), wide(atlas::HEIGHT));
        let tint = color(ink);
        let passes = if bold { 2 } else { 1 };
        for pass in 0..passes {
            let mut pen = position.x
                + if pass == 1 {
                    (size / 22.0).max(0.5)
                } else {
                    0.0
                };
            for character in text.chars() {
                let (glyph, region) = atlas::glyph_of(character);
                let options = ImageOptions::tinted(tint)
                    .uv(Rect::from_xywh(
                        wide(region.x) / atlas_width,
                        wide(region.y) / atlas_height,
                        wide(region.width) / atlas_width,
                        wide(region.height) / atlas_height,
                    ))
                    .alpha_mask(true);
                canvas.image(
                    self.baked,
                    Rect::from_xywh(
                        pen - wide(glyphs::BEARING) * zoom,
                        position.y,
                        wide(region.width) * zoom,
                        wide(region.height) * zoom,
                    ),
                    &options,
                );
                pen += wide(glyph.advance) * zoom;
            }
        }
    }
}
