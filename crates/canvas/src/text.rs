//! Text: laid-out glyphs from `renew-font` drawn from the canvas's two
//! glyph atlases.
//!
//! Upright text at ordinary sizes is drawn from the coverage atlas,
//! rasterised at the physical size it lands at, with sub-pixel horizontal
//! positions and whole-pixel baselines. Rotated, skewed, very large or
//! decorated text (outline, shadow, glow), text under a scaled world
//! anchor, and any glyph the coverage atlas has no room left for, is
//! drawn from the distance-field atlas, which stays sharp under any
//! transform and holds one image per glyph whatever its size.

use renew_font::{
    AtlasConfig, AtlasMode, FaceId, FontLibrary, GlyphAtlas, GlyphKey, GlyphKind, LayoutOptions,
    PositionedGlyph, TextLayout, TextStyle,
};
use renew_math::{Color, Rect, Vec2};

use crate::affine::AffineExt;
use crate::canvas::{Canvas, Prim, TextureRef, premultiply};
use crate::instance::{FLAG_MSDF, KIND_GLYPH, KIND_SDF_GLYPH};
use crate::paint::{CornerRadii, Paint, Shadow};

/// Width, and first height, of both glyph atlases, in texels.
const ATLAS_SIDE: u32 = 1024;
/// How tall an atlas may grow before its least recently used glyphs make
/// room instead.
const ATLAS_MAX_HEIGHT: u32 = 4096;
/// Pixels per em the distance fields are stored at. The field has three
/// channels, which keeps corners square far above this size.
const SDF_SIZE: f32 = 32.0;
/// Texels of distance stored each side of a glyph's edge: an eighth of an em.
const SDF_SPREAD: f32 = 4.0;
/// Above this many physical pixels per em, text is drawn from the
/// distance-field atlas rather than rasterised at size.
const COVERAGE_MAX_SIZE: f32 = 96.0;

/// Decorations drawn from a glyph's distance field. Any of them moves the
/// run to the distance-field atlas.
///
/// How far an outline, shadow blur or glow can reach is bounded by the
/// field: an eighth of the font size from the glyph's edge, less half a
/// pixel ([`Canvas::text_effect_reach`]). An effect asking for more is
/// drawn at that reach, and the draw is counted in
/// [`CanvasStats::clamped_effects`](crate::CanvasStats::clamped_effects).
///
/// Widths, radii and blurs that are negative or not a number count as
/// zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextEffects {
    /// Outline thickness outside the glyph edge, in the units of the
    /// current transform. Zero for none.
    pub outline_width: f32,
    /// The outline's colour.
    pub outline_color: Color,
    /// Where the shadow falls relative to the text.
    pub shadow_offset: Vec2,
    /// How soft the shadow's edge is.
    pub shadow_blur: f32,
    /// The shadow's colour; zero alpha for no shadow.
    pub shadow_color: Color,
    /// How far the glow reaches from the glyph edge. Zero for none.
    pub glow_radius: f32,
    /// The glow's colour.
    pub glow_color: Color,
    /// Paint the glyphs with this instead of their own colours: a
    /// gradient across a title, in the coordinates of the current
    /// transform. Does not by itself move the run to the distance field.
    pub fill: Option<Paint>,
}

impl Default for TextEffects {
    fn default() -> Self {
        Self {
            outline_width: 0.0,
            outline_color: Color::BLACK,
            shadow_offset: Vec2::ZERO,
            shadow_blur: 0.0,
            shadow_color: Color::TRANSPARENT,
            glow_radius: 0.0,
            glow_color: Color::TRANSPARENT,
            fill: None,
        }
    }
}

impl TextEffects {
    /// No decoration.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// With an outline of `width` in `color`.
    #[must_use]
    pub fn outline(mut self, width: f32, color: Color) -> Self {
        self.outline_width = width;
        self.outline_color = color;
        self
    }

    /// With a shadow displaced by `offset`, softened by `blur`, in `color`.
    #[must_use]
    pub fn shadow(mut self, offset: Vec2, blur: f32, color: Color) -> Self {
        self.shadow_offset = offset;
        self.shadow_blur = blur;
        self.shadow_color = color;
        self
    }

    /// With a glow reaching `radius` from the glyphs, in `color`.
    #[must_use]
    pub fn glow(mut self, radius: f32, color: Color) -> Self {
        self.glow_radius = radius;
        self.glow_color = color;
        self
    }

    /// With `paint` filling the glyphs instead of their own colours.
    #[must_use]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Self {
        self.fill = Some(paint.into());
        self
    }

    fn any(&self) -> bool {
        self.outline_width > 0.0
            || self.shadow_color.a > 0.0
            || (self.glow_radius > 0.0 && self.glow_color.a > 0.0)
    }
}

/// The canvas's glyph atlases and its scratch layout.
#[derive(Default)]
pub(crate) struct TextState {
    pub coverage: Option<GlyphAtlas>,
    pub sdf: Option<GlyphAtlas>,
    layout: Option<TextLayout>,
    /// Scratch: the glyphs of a run that go to the distance field.
    listed: Vec<u32>,
    force_sdf: bool,
    /// Counts glyph passes whose effect was held to the field's reach.
    clamped: u32,
    /// Shared with the renderer whose glyph textures mirror these atlases.
    pub pairing: Option<std::sync::Arc<()>>,
}

impl core::fmt::Debug for TextState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TextState")
            .field("coverage", &self.coverage.is_some())
            .field("sdf", &self.sdf.is_some())
            .field("force_sdf", &self.force_sdf)
            .finish_non_exhaustive()
    }
}

impl TextState {
    pub(crate) fn begin_frame(&mut self) {
        if let Some(atlas) = &mut self.coverage {
            atlas.begin_frame();
        }
        if let Some(atlas) = &mut self.sdf {
            atlas.begin_frame();
        }
    }
}

/// One distance-field pass over a run: fill colour, the field's shift and
/// softness in physical pixels, an optional outline.
#[derive(Clone, Copy)]
struct SdfPass {
    /// What fills the glyphs; `None` for each glyph's own colour.
    paint: Option<Paint>,
    offset: Vec2,
    outline: f32,
    outline_color: [f32; 4],
    softness: f32,
    dilate: f32,
}

/// Which glyphs of a run a distance-field pass draws.
#[derive(Clone, Copy)]
enum Select<'a> {
    All,
    /// The glyphs at these indices.
    Listed(&'a [u32]),
}

/// A width, radius or blur as given, or zero when negative or not a
/// number.
fn amount(value: f32) -> f32 {
    if value > 0.0 && value.is_finite() {
        value
    } else {
        0.0
    }
}

/// The size of one unwrapped line of `text` in `style`, in layout units.
/// `scratch` is the layout it is worked out in; keep one and pass it each
/// time, and measuring allocates nothing once it has grown.
///
/// Needs no canvas: for layout code that runs before, or apart from,
/// drawing.
pub fn measure_text(
    fonts: &FontLibrary,
    style: &TextStyle,
    text: &str,
    scratch: &mut TextLayout,
) -> Vec2 {
    scratch.layout(fonts, text, style, &LayoutOptions::default());
    Vec2::new(scratch.width(), scratch.height())
}

impl Canvas {
    /// Draw every run from the distance-field atlas, whatever its size or
    /// transform: for interfaces that zoom or live in the world.
    pub fn set_sdf_text(&mut self, always: bool) {
        self.text.force_sdf = always;
    }

    /// Draw a laid-out block of text with its top-left corner at `origin`,
    /// in each glyph's own colour.
    pub fn text_layout(&mut self, fonts: &FontLibrary, layout: &TextLayout, origin: Vec2) {
        self.text_layout_with(fonts, layout, origin, &TextEffects::default());
    }

    /// How far an outline, glow or shadow blur can reach from the edge of
    /// text of `size` (layout pixels per em) under the current transform,
    /// in the units of that transform. More than this is drawn at this.
    #[must_use]
    pub fn text_effect_reach(&self, size: f32) -> f32 {
        let scale = self.device_transform().mean_scale();
        if !(scale > 1e-6 && scale.is_finite() && size > 0.0 && size.is_finite()) {
            return 0.0;
        }
        (SDF_SPREAD * size / SDF_SIZE - 0.5 / scale).max(0.0)
    }

    /// Draw a laid-out block of text with outline, shadow or glow.
    ///
    /// Underlines and strike-throughs take the same outline, shadow and
    /// fill as the glyphs they belong to.
    pub fn text_layout_with(
        &mut self,
        fonts: &FontLibrary,
        layout: &TextLayout,
        origin: Vec2,
        effects: &TextEffects,
    ) {
        if !origin.is_finite() {
            return;
        }
        let xform = self.device_transform();
        let m = xform.m();
        let upright = xform.is_axis_aligned()
            && m[0] > 0.0
            && m[3] > 0.0
            && (m[0] - m[3]).abs() <= 0.01 * m[3];
        let decorated = effects.any();
        let scale = xform.mean_scale();
        if !(scale > 0.0 && scale.is_finite()) {
            return;
        }
        let glyphs = layout.glyphs();
        let outline_width = amount(effects.outline_width);
        let shadowed = effects.shadow_color.a > 0.0;
        let bar = |b: &renew_font::Decoration, grow: f32, shift: Vec2| {
            Rect::from_xywh(
                origin.x + b.x + shift.x - grow,
                origin.y + b.y + shift.y - grow,
                b.width + 2.0 * grow,
                b.height + 2.0 * grow,
            )
        };
        if shadowed {
            let blur = amount(effects.shadow_blur);
            for b in layout.decorations() {
                let rect = bar(b, outline_width, Vec2::ZERO);
                if blur > 0.0 {
                    self.drop_shadow(
                        rect,
                        CornerRadii::ZERO,
                        &Shadow::new(effects.shadow_offset, blur, effects.shadow_color),
                    );
                } else {
                    self.fill_rect(
                        bar(b, outline_width, effects.shadow_offset),
                        effects.shadow_color,
                    );
                }
            }
        }
        if decorated || self.text.force_sdf || self.field_text() || !upright {
            let before = self.text.clamped;
            let glow = amount(effects.glow_radius);
            if glow > 0.0 && effects.glow_color.a > 0.0 {
                let reach = glow * scale;
                self.sdf_run(
                    fonts,
                    glyphs,
                    origin,
                    &SdfPass {
                        paint: Some(Paint::Solid(effects.glow_color)),
                        offset: Vec2::ZERO,
                        outline: 0.0,
                        outline_color: [0.0; 4],
                        softness: (reach * 0.5).max(0.25),
                        dilate: reach * 0.5,
                    },
                    Select::All,
                );
            }
            if shadowed && effects.shadow_offset.is_finite() {
                self.sdf_run(
                    fonts,
                    glyphs,
                    origin,
                    &SdfPass {
                        paint: Some(Paint::Solid(effects.shadow_color)),
                        offset: effects.shadow_offset,
                        outline: 0.0,
                        outline_color: [0.0; 4],
                        softness: amount(effects.shadow_blur) * scale * 0.5,
                        dilate: outline_width * scale,
                    },
                    Select::All,
                );
            }
            if outline_width > 0.0 {
                for b in layout.decorations() {
                    self.fill_rect(bar(b, outline_width, Vec2::ZERO), effects.outline_color);
                }
            }
            let outline_color = premultiply(
                effects.outline_color,
                self.current_blend(),
                self.current_opacity(),
            );
            self.sdf_run(
                fonts,
                glyphs,
                origin,
                &SdfPass {
                    paint: effects.fill,
                    offset: Vec2::ZERO,
                    outline: outline_width * scale,
                    outline_color,
                    softness: 0.0,
                    dilate: 0.0,
                },
                Select::All,
            );
            if self.text.clamped != before {
                // Once per draw, however many glyphs or passes it took.
                self.count_clamped_effect();
            }
        } else {
            self.coverage_run(fonts, glyphs, origin, m, effects.fill);
        }
        for b in layout.decorations() {
            let c = b.color;
            let paint = effects
                .fill
                .unwrap_or(Paint::Solid(Color::rgba(c[0], c[1], c[2], c[3])));
            self.fill_rect(bar(b, 0.0, Vec2::ZERO), paint);
        }
    }

    fn coverage_run(
        &mut self,
        fonts: &FontLibrary,
        glyphs: &[PositionedGlyph],
        origin: Vec2,
        m: [f32; 6],
        fill: Option<Paint>,
    ) {
        let mut atlas = self.text.coverage.take().unwrap_or_else(|| {
            GlyphAtlas::new(AtlasConfig {
                max_height: ATLAS_MAX_HEIGHT,
                ..AtlasConfig::coverage(ATLAS_SIDE, ATLAS_SIDE)
            })
        });
        // The glyphs the coverage atlas cannot serve — too big to
        // rasterise at size, or no room left for them this frame — come
        // from the distance field instead.
        let mut listed = core::mem::take(&mut self.text.listed);
        listed.clear();
        for (index, glyph) in glyphs.iter().enumerate() {
            if !drawable(glyph) {
                continue;
            }
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let size = glyph.size * m[3];
            if !(size <= COVERAGE_MAX_SIZE) {
                listed.push(index);
                continue;
            }
            let pen_x = m[0] * (origin.x + glyph.x) + m[4];
            let pen_y = m[3] * (origin.y + glyph.y) + m[5];
            let refused = atlas.dropped_glyphs();
            let Some(placed) = atlas.glyph(
                fonts,
                GlyphKey {
                    face: glyph.face,
                    glyph: glyph.glyph,
                    size,
                    subpixel_x: pen_x,
                },
            ) else {
                // Nothing to draw (a glyph with no outline), unless the
                // atlas said it had no room.
                if atlas.dropped_glyphs() != refused {
                    listed.push(index);
                }
                continue;
            };
            let x0 = pen_x.floor() + placed.left;
            let y0 = pen_y.round() - placed.top;
            let mut prim = Prim::new(KIND_GLYPH, [x0, y0, x0 + placed.width, y0 + placed.height]);
            prim.texture = TextureRef::GlyphCoverage;
            // In texels: the shader divides by the atlas size it finds bound.
            prim.uv = [
                placed.rect.x as f32,
                placed.rect.y as f32,
                (placed.rect.x + placed.rect.width) as f32,
                (placed.rect.y + placed.rect.height) as f32,
            ];
            let c = glyph.color;
            let paint = fill.unwrap_or(Paint::Solid(Color::rgba(c[0], c[1], c[2], c[3])));
            self.push_device(&prim, &paint);
        }
        self.text.coverage = Some(atlas);
        if !listed.is_empty() {
            self.sdf_run(
                fonts,
                glyphs,
                origin,
                &SdfPass {
                    paint: fill,
                    offset: Vec2::ZERO,
                    outline: 0.0,
                    outline_color: [0.0; 4],
                    softness: 0.0,
                    dilate: 0.0,
                },
                Select::Listed(&listed),
            );
        }
        self.text.listed = listed;
    }

    /// Draw the selected glyphs of a run from the distance-field atlas.
    fn sdf_run(
        &mut self,
        fonts: &FontLibrary,
        glyphs: &[PositionedGlyph],
        origin: Vec2,
        pass: &SdfPass,
        select: Select<'_>,
    ) {
        let mut atlas = self.text.sdf.take().unwrap_or_else(|| {
            GlyphAtlas::new(AtlasConfig {
                max_height: ATLAS_MAX_HEIGHT,
                ..AtlasConfig::msdf(ATLAS_SIDE, ATLAS_SIDE, SDF_SIZE, SDF_SPREAD)
            })
        });
        let (field_size, spread) = match atlas.mode() {
            AtlasMode::Sdf { size, spread } => (size.max(1.0), spread),
            AtlasMode::Coverage => (SDF_SIZE, SDF_SPREAD),
        };
        let multi_channel = atlas.channels() == 3;
        let scale = self.device_transform().mean_scale();
        let count = match select {
            Select::All => glyphs.len(),
            Select::Listed(list) => list.len(),
        };
        for n in 0..count {
            let index = match select {
                Select::All => n,
                Select::Listed(list) => list.get(n).map_or(usize::MAX, |i| *i as usize),
            };
            let Some(glyph) = glyphs.get(index) else {
                continue;
            };
            if !drawable(glyph) {
                continue;
            }
            let refused = atlas.dropped_glyphs();
            let Some(placed) = atlas.glyph(
                fonts,
                GlyphKey {
                    face: glyph.face,
                    glyph: glyph.glyph,
                    size: glyph.size,
                    subpixel_x: 0.0,
                },
            ) else {
                if atlas.dropped_glyphs() != refused {
                    // Neither atlas can hold it: it is missing from the
                    // picture, and the frame's statistics say so.
                    self.count_dropped_glyph();
                }
                continue;
            };
            let x0 = origin.x + pass.offset.x + glyph.x + placed.left;
            let y0 = origin.y + pass.offset.y + glyph.y - placed.top;
            let mut prim = Prim::new(
                KIND_SDF_GLYPH,
                [x0, y0, x0 + placed.width, y0 + placed.height],
            );
            prim.texture = TextureRef::GlyphSdf;
            if multi_channel {
                prim.flags |= FLAG_MSDF;
            }
            // In texels: the shader divides by the atlas size it finds bound.
            prim.uv = [
                placed.rect.x as f32,
                placed.rect.y as f32,
                (placed.rect.x + placed.rect.width) as f32,
                (placed.rect.y + placed.rect.height) as f32,
            ];
            // The field only knows distances up to `spread` texels from the
            // edge; an effect asking for more is held to what it can show,
            // so that it fades out before the quad's border.
            let limit = (spread * glyph.size * scale / field_size - 0.5).max(0.0);
            let dilate = pass.dilate.min(limit);
            let softness = pass.softness.min((limit - dilate).max(0.0));
            let outline = pass.outline.min(limit);
            if dilate < pass.dilate || softness < pass.softness || outline < pass.outline {
                self.text.clamped = self.text.clamped.wrapping_add(1);
            }
            prim.extra = [2.0 * spread, outline, softness, dilate];
            prim.color2 = pass.outline_color;
            let c = glyph.color;
            let paint = pass
                .paint
                .unwrap_or(Paint::Solid(Color::rgba(c[0], c[1], c[2], c[3])));
            self.push(&prim, &paint);
        }
        self.text.sdf = Some(atlas);
    }

    fn scratch_layout(&mut self, fonts: &FontLibrary, style: &TextStyle, text: &str) -> TextLayout {
        let mut layout = self.text.layout.take().unwrap_or_default();
        layout.layout(fonts, text, style, &LayoutOptions::default());
        layout
    }

    /// Draw one unwrapped line of `text` with the top-left corner of its
    /// line box at `position`.
    pub fn text(
        &mut self,
        fonts: &FontLibrary,
        face: FaceId,
        size: f32,
        text: &str,
        position: Vec2,
        color: Color,
    ) {
        let mut style = TextStyle::new(face, size);
        style.color = color.to_array();
        self.text_with(fonts, &style, text, position, &TextEffects::default());
    }

    /// Draw one unwrapped line of `text` in `style`, with decorations.
    pub fn text_with(
        &mut self,
        fonts: &FontLibrary,
        style: &TextStyle,
        text: &str,
        position: Vec2,
        effects: &TextEffects,
    ) {
        let layout = self.scratch_layout(fonts, style, text);
        self.text_layout_with(fonts, &layout, position, effects);
        self.text.layout = Some(layout);
    }

    /// Lay `text` out inside `rect` and draw it: wrapping, alignment,
    /// line limits and overflow come from `options`, whose `max_width` and
    /// `max_height` are replaced by the rectangle's size. The one call for
    /// a label centred in a button or a paragraph in a panel.
    pub fn text_box(
        &mut self,
        fonts: &FontLibrary,
        style: &TextStyle,
        text: &str,
        rect: Rect,
        options: &LayoutOptions,
        effects: &TextEffects,
    ) {
        let mut fitted = *options;
        fitted.max_width = (rect.max.x - rect.min.x).max(0.0);
        fitted.max_height = (rect.max.y - rect.min.y).max(0.0);
        let mut layout = self.text.layout.take().unwrap_or_default();
        layout.layout(fonts, text, style, &fitted);
        self.text_layout_with(fonts, &layout, rect.min, effects);
        self.text.layout = Some(layout);
    }

    /// The size of one unwrapped line of `text`, in the units of the
    /// current transform. The free function [`measure_text`] does the
    /// same without a canvas.
    pub fn measure_text(
        &mut self,
        fonts: &FontLibrary,
        face: FaceId,
        size: f32,
        text: &str,
    ) -> Vec2 {
        let layout = self.scratch_layout(fonts, &TextStyle::new(face, size), text);
        let measured = Vec2::new(layout.width(), layout.height());
        self.text.layout = Some(layout);
        measured
    }
}

fn drawable(glyph: &PositionedGlyph) -> bool {
    !matches!(
        glyph.kind,
        GlyphKind::Space | GlyphKind::Tab | GlyphKind::Newline | GlyphKind::ZeroWidth
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::{INSTANCE_STRIDE, KIND_ROUND_BOX, KIND_SHADOW};
    use crate::paint::LinearGradient;

    fn fonts() -> (FontLibrary, FaceId) {
        let mut fonts = FontLibrary::new();
        let face = fonts.load(crate::test_font::bytes()).unwrap();
        (fonts, face)
    }

    fn fresh() -> Canvas {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(400.0, 200.0), 1.0);
        canvas
    }

    /// The kind of every recorded instance, in order.
    fn kinds(canvas: &Canvas) -> Vec<u32> {
        canvas
            .instance_bytes()
            .chunks(INSTANCE_STRIDE)
            .map(|record| u32::from_le_bytes(record[176..180].try_into().unwrap()) & 0xF)
            .collect()
    }

    /// Four floats of instance `index`, starting at byte `at` of its record.
    fn group(canvas: &Canvas, index: usize, at: usize) -> [f32; 4] {
        let start = index * INSTANCE_STRIDE + at;
        let bytes = &canvas.instance_bytes()[start..start + 16];
        core::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
    }

    fn flags(canvas: &Canvas, index: usize) -> u32 {
        let start = index * INSTANCE_STRIDE + 176;
        u32::from_le_bytes(
            canvas.instance_bytes()[start..start + 4]
                .try_into()
                .unwrap(),
        )
    }

    #[test]
    fn upright_text_is_rasterised_at_size_on_whole_pixel_baselines() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        assert!(format!("{:?}", canvas.text).contains("coverage: false"));
        canvas.text(
            &fonts,
            face,
            16.0,
            "A B",
            Vec2::new(10.25, 20.4),
            Color::WHITE,
        );
        // The space has no outline and costs nothing.
        assert_eq!(kinds(&canvas), [KIND_GLYPH, KIND_GLYPH]);
        for index in 0..2 {
            let rect = group(&canvas, index, 0);
            assert_eq!(rect[1], rect[1].round(), "{rect:?}");
            assert_eq!(rect[0], rect[0].round(), "{rect:?}");
        }
        let debug = format!("{:?}", canvas.text);
        assert!(debug.contains("coverage: true") && debug.contains("sdf: false"));
        // The two glyphs sit one advance (600 units at 16 px) apart, plus
        // the space's 300.
        let gap = group(&canvas, 1, 0)[0] - group(&canvas, 0, 0)[0];
        assert!((gap - 14.4).abs() <= 1.0, "{gap}");
    }

    #[test]
    fn large_rotated_forced_or_scaled_text_comes_from_the_distance_field() {
        let (fonts, face) = fonts();
        let draw = |setup: &dyn Fn(&mut Canvas), size: f32| {
            let mut canvas = fresh();
            setup(&mut canvas);
            canvas.text(
                &fonts,
                face,
                size,
                "AB",
                Vec2::new(10.0, 10.0),
                Color::WHITE,
            );
            kinds(&canvas)
        };
        let sdf = [KIND_SDF_GLYPH, KIND_SDF_GLYPH];
        assert_eq!(draw(&|_| {}, 16.0), [KIND_GLYPH, KIND_GLYPH]);
        assert_eq!(draw(&|_| {}, 200.0), sdf);
        assert_eq!(draw(&|c| c.rotate(0.3), 16.0), sdf);
        assert_eq!(draw(&|c| c.set_sdf_text(true), 16.0), sdf);
        assert_eq!(draw(&|c| c.scale_by(Vec2::new(2.0, 1.0)), 16.0), sdf);
        let mirrored = |c: &mut Canvas| {
            c.translate(Vec2::new(300.0, 0.0));
            c.scale_by(Vec2::new(-1.0, 1.0));
        };
        assert_eq!(draw(&mirrored, 16.0), sdf);
        // The field is multi-channel, and the shader is told so.
        let mut canvas = fresh();
        canvas.set_sdf_text(true);
        canvas.text(&fonts, face, 16.0, "A", Vec2::ZERO, Color::WHITE);
        assert_ne!(flags(&canvas, 0) & FLAG_MSDF, 0);
        assert!(format!("{:?}", canvas.text).contains("sdf: true"));
    }

    #[test]
    fn text_at_a_position_or_scale_that_is_not_finite_draws_nothing() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        canvas.text(
            &fonts,
            face,
            16.0,
            "AB",
            Vec2::new(f32::NAN, 0.0),
            Color::WHITE,
        );
        canvas.scale_by(Vec2::ZERO);
        canvas.text(&fonts, face, 16.0, "AB", Vec2::ZERO, Color::WHITE);
        assert_eq!(canvas.instance_bytes(), []);
    }

    #[test]
    fn decorations_take_the_shadow_outline_and_fill_of_their_glyphs() {
        let (fonts, face) = fonts();
        let style = TextStyle::new(face, 20.0).underline(true);
        let mut layout = TextLayout::new();
        layout.layout(&fonts, "AB", &style, &LayoutOptions::default());
        assert_eq!(layout.decorations().len(), 1);
        let bar = layout.decorations()[0];
        let origin = Vec2::new(30.0, 40.0);

        // A hard shadow: the bar is drawn again, displaced.
        let mut canvas = fresh();
        let hard = TextEffects::none().shadow(Vec2::new(3.0, 4.0), 0.0, Color::BLACK);
        canvas.text_layout_with(&fonts, &layout, origin, &hard);
        let sdf = KIND_SDF_GLYPH;
        assert_eq!(
            kinds(&canvas),
            [KIND_ROUND_BOX, sdf, sdf, sdf, sdf, KIND_ROUND_BOX]
        );
        let shadow = group(&canvas, 0, 0);
        let own = group(&canvas, 5, 0);
        let width = |r: [f32; 4]| r[2] - r[0];
        assert!((width(shadow) - width(own)).abs() < 1e-3);
        assert!((width(own) - bar.width).abs() < 1e-3);

        // A soft shadow is a blurred box under the bar.
        let mut canvas = fresh();
        let soft = TextEffects::none().shadow(Vec2::new(3.0, 4.0), 2.0, Color::BLACK);
        canvas.text_layout_with(&fonts, &layout, origin, &soft);
        assert_eq!(kinds(&canvas)[0], KIND_SHADOW);

        // An outline grows the bar by its width each way, behind the bar.
        let mut canvas = fresh();
        let outlined = TextEffects::none().outline(1.5, Color::RED);
        canvas.text_layout_with(&fonts, &layout, origin, &outlined);
        assert_eq!(kinds(&canvas), [KIND_ROUND_BOX, sdf, sdf, KIND_ROUND_BOX]);
        let grown = group(&canvas, 0, 0);
        let plain = group(&canvas, 3, 0);
        assert!((width(grown) - width(plain) - 3.0).abs() < 1e-3);

        // A fill paints the bar as well as the glyphs.
        let mut canvas = fresh();
        let rect = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);
        let gradient =
            TextEffects::none().fill(LinearGradient::vertical(rect, Color::RED, Color::BLUE));
        canvas.text_layout_with(&fonts, &layout, origin, &gradient);
        assert_eq!(kinds(&canvas), [KIND_GLYPH, KIND_GLYPH, KIND_ROUND_BOX]);
        let gradient_bits = 3 << crate::instance::PAINT_SHIFT;
        for index in 0..3 {
            assert_ne!(flags(&canvas, index) & gradient_bits, 0, "{index}");
        }
    }

    #[test]
    fn a_gradient_fill_on_field_glyphs_keeps_the_outline_colour() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        let rect = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);
        let effects = TextEffects::none()
            .outline(1.0, Color::RED)
            .fill(LinearGradient::vertical(rect, Color::WHITE, Color::BLUE));
        let style = TextStyle::new(face, 20.0);
        canvas.text_with(&fonts, &style, "A", Vec2::new(10.0, 10.0), &effects);
        assert_eq!(kinds(&canvas), [KIND_SDF_GLYPH]);
        // The outline colour stays in the second colour group, so the
        // gradient's matrix rides in the first shape group instead.
        assert_eq!(group(&canvas, 0, 96), [1.0, 0.0, 0.0, 1.0]);
        let matrix = group(&canvas, 0, 48);
        assert!(matrix != [0.0; 4], "{matrix:?}");
    }

    #[test]
    fn an_effect_beyond_the_fields_reach_is_held_to_it_and_counted_once() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        let reach = canvas.text_effect_reach(16.0);
        assert!((reach - 1.5).abs() < 1e-6, "{reach}");
        let style = TextStyle::new(face, 16.0);
        let modest = TextEffects::none().glow(1.0, Color::BLUE);
        canvas.text_with(&fonts, &style, "AB", Vec2::new(10.0, 10.0), &modest);
        assert_eq!(canvas.stats().clamped_effects, 0);
        let wide = TextEffects::none()
            .glow(40.0, Color::BLUE)
            .outline(40.0, Color::RED);
        canvas.text_with(&fonts, &style, "AB", Vec2::new(10.0, 60.0), &wide);
        assert_eq!(canvas.stats().clamped_effects, 1);
        // The glow's quads were held to the reach: the dilation stored
        // in each is at most what the field can show.
        let extra = group(&canvas, 4, 128);
        assert!(extra[3] <= reach + 1e-4, "{extra:?}");
        assert!(extra[1] <= reach + 1e-4, "{extra:?}");
    }

    #[test]
    fn glyphs_the_coverage_atlas_has_no_room_for_come_from_the_field() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        // An atlas with room for very little: what the canvas does when
        // its real one fills within a frame.
        // The smallest atlas there is, 64 texels square, and glyphs 63
        // pixels tall plus padding.
        canvas.text.coverage = Some(GlyphAtlas::new(AtlasConfig::coverage(64, 64)));
        canvas.text(
            &fonts,
            face,
            90.0,
            "AB",
            Vec2::new(10.0, 10.0),
            Color::WHITE,
        );
        assert_eq!(kinds(&canvas), [KIND_SDF_GLYPH, KIND_SDF_GLYPH]);
        assert_eq!(canvas.stats().dropped_glyphs, 0);
    }

    #[test]
    fn a_glyph_neither_atlas_can_hold_is_counted_as_dropped() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        // Both atlases at their smallest; the field is stored at 256
        // pixels per em, far larger than the atlas.
        canvas.text.coverage = Some(GlyphAtlas::new(AtlasConfig::coverage(64, 64)));
        canvas.text.sdf = Some(GlyphAtlas::new(AtlasConfig::msdf(64, 64, 256.0, 4.0)));
        canvas.text(
            &fonts,
            face,
            90.0,
            "AB",
            Vec2::new(10.0, 10.0),
            Color::WHITE,
        );
        assert_eq!(canvas.instance_bytes(), []);
        assert_eq!(canvas.stats().dropped_glyphs, 2);
    }

    #[test]
    fn a_single_channel_field_atlas_is_read_as_one() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        canvas.set_sdf_text(true);
        canvas.text.sdf = Some(GlyphAtlas::new(AtlasConfig::sdf(256, 256, 24.0, 3.0)));
        canvas.text(&fonts, face, 16.0, "A", Vec2::ZERO, Color::WHITE);
        assert_eq!(kinds(&canvas), [KIND_SDF_GLYPH]);
        assert_eq!(flags(&canvas, 0) & FLAG_MSDF, 0);
        // The shader's distance range is the atlas's own spread, doubled.
        assert_eq!(group(&canvas, 0, 128)[0], 6.0);
        // An atlas that holds no field at all is read with the canvas's
        // own field parameters.
        let mut canvas = fresh();
        canvas.set_sdf_text(true);
        canvas.text.sdf = Some(GlyphAtlas::new(AtlasConfig::coverage(256, 256)));
        canvas.text(&fonts, face, 16.0, "A", Vec2::ZERO, Color::WHITE);
        assert_eq!(group(&canvas, 0, 128)[0], 2.0 * SDF_SPREAD);
    }

    #[test]
    fn characters_without_an_outline_draw_nothing_and_are_not_dropped() {
        let (fonts, face) = fonts();
        // U+E000 maps to a glyph with no outline; the space is a space.
        for forced in [false, true] {
            let mut canvas = fresh();
            canvas.set_sdf_text(forced);
            canvas.text(&fonts, face, 16.0, "A \u{E000}B", Vec2::ZERO, Color::WHITE);
            let kind = if forced { KIND_SDF_GLYPH } else { KIND_GLYPH };
            assert_eq!(kinds(&canvas), [kind, kind], "forced {forced}");
            assert_eq!(canvas.stats().dropped_glyphs, 0);
        }
    }

    #[test]
    fn boxes_and_measures_agree_with_the_layout() {
        let (fonts, face) = fonts();
        let mut canvas = fresh();
        let size = canvas.measure_text(&fonts, face, 10.0, "AB");
        let mut scratch = TextLayout::new();
        let free = measure_text(&fonts, &TextStyle::new(face, 10.0), "AB", &mut scratch);
        assert_eq!(size, free);
        assert!((size.x - 12.0).abs() < 1e-4, "{size:?}");
        let rect = Rect::from_xywh(5.0, 5.0, 100.0, 50.0);
        canvas.text_box(
            &fonts,
            &TextStyle::new(face, 10.0),
            "AB AB",
            rect,
            &LayoutOptions::default(),
            &TextEffects::none(),
        );
        assert_eq!(kinds(&canvas), [KIND_GLYPH; 4]);
        assert!(group(&canvas, 0, 0)[0] >= 5.0);
    }
}
