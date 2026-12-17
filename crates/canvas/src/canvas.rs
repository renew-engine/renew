//! The recorder: one frame of draw commands turned into instance records,
//! uniform pages and batches. No GPU type appears here.

use renew_math::{Affine2, Color, Rect, Vec2};

use crate::affine::AffineExt;
use crate::cells::Binner;
use crate::instance::{
    CELL_CORNER_BYTES, Compositing, FLAG_ADDITIVE, FLAG_DASHED, FLAG_FLAT, FLAG_FULL_CIRCLE,
    FLAG_INNER, FLAG_KNOCKOUT, FLAG_NO_PAD, FLAG_PREMULTIPLIED, FLAG_RAMP_SRGB, FLAG_ROUND_CAPS,
    FLAG_TEXTURED, FLAG_WOBBLE, INSTANCE_STRIDE, Instance, KIND_ARC, KIND_CELL, KIND_CONVEX,
    KIND_ELLIPSE, KIND_ROUND_BOX, KIND_SDF_GLYPH, KIND_SHADOW, KIND_TRIANGLE, MASK_COUNT,
    MAX_CELL_CORNERS, MaskRecord, PAGE_BYTES, PAINT_LINEAR, PAINT_RADIAL, PAINT_SHIFT, PAINT_SWEEP,
    RAMP_BASE, RAMP_BYTES, RAMP_COUNT, SPREAD_SHIFT, write_mask, write_ramp, write_viewport,
};
use crate::mask::MaskAtlas;
use crate::paint::{
    BlendMode, CornerRadii, Dash, GradientSpread, GradientStops, LineCap, LineJoin, Paint, Shadow,
    Stroke, StrokeAlign, Wobble,
};
use crate::path::Path;
use crate::tess::{Tessellator, Tri};
use crate::text::TextState;

const NONE: u32 = u32::MAX;

/// A handle to an image registered with a
/// [`CanvasRenderer`](crate::CanvasRenderer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
    pub(crate) premultiplied: bool,
}

/// What one of a batch's three texture slots reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextureRef {
    /// Nothing; the renderer binds a white texel.
    None,
    /// A registered image.
    Image(ImageId),
    /// The coverage glyph atlas.
    GlyphCoverage,
    /// The distance-field glyph atlas.
    GlyphSdf,
    /// A page of the atlas of path coverage masks.
    PathMask(u32),
}

/// A run of consecutive instances drawn with one set of bindings.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Batch {
    pub first: u32,
    pub count: u32,
    pub textures: [TextureRef; 3],
    pub page: u32,
    pub compositing: Compositing,
    /// The union of the clip rectangles of the draws in the batch, in
    /// physical pixels: nothing in the batch can touch a pixel outside it.
    pub bounds: [f32; 4],
}

/// A rectangle that contains nothing, for growing a union from.
const EMPTY_BOUNDS: [f32; 4] = [
    f32::INFINITY,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::NEG_INFINITY,
];

/// What one frame cost, for overlays and budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanvasStats {
    /// Instances recorded (analytic shapes, glyphs, image pieces, triangles).
    pub primitives: u32,
    /// Batches, which is the number of draw calls the frame needs.
    pub draw_calls: u32,
    /// Vertices the GPU will shade (six per instance).
    pub vertices: u32,
    /// Triangles produced by tessellation (strokes, polygons, paths, meshes).
    pub triangles: u32,
    /// Draws dropped because they fell entirely outside the clip.
    pub culled: u32,
    /// Distinct gradient ramps uploaded.
    pub gradients: u32,
    /// Shader clip masks uploaded.
    pub clip_masks: u32,
    /// Path coverage masks rasterised this frame (the rest were found in
    /// the cache).
    pub masks: u32,
    /// Fills not drawn because the mask atlas had no room left this
    /// frame even for an eighth of their resolution. Room is made at the
    /// next frame.
    pub dropped_fills: u32,
    /// Fills drawn from a mask of reduced resolution (softer edges)
    /// because every page of the mask atlas held masks already drawn this
    /// frame; the atlas's budget is four pages of 2048 x 8192 coverage
    /// texels. They are rasterised again at full resolution once there is
    /// room.
    pub degraded_fills: u32,
    /// Glyphs not drawn because neither glyph atlas could hold them.
    pub dropped_glyphs: u32,
    /// Text draws whose outline, shadow or glow asked for more reach than
    /// the distance field stores, and were held to it.
    pub clamped_effects: u32,
    /// Rounded clips pushed deeper than [`MAX_CLIP_MASKS`] and replaced
    /// by their bounding rectangle.
    pub flattened_clips: u32,
    /// Strokes too dense to composite once on the GPU (more than a few
    /// hundred triangles over one 8 x 8 pixel cell, or more corners than
    /// the frame's cell buffer holds), drawn as plain triangles instead:
    /// if one is translucent, it blends twice where it overlaps itself.
    pub dense_strokes: u32,
}

/// How many rounded (or rotated) clips can be nested and all be honoured
/// exactly. One pushed deeper clips to its bounding rectangle instead.
pub const MAX_CLIP_MASKS: usize = 16;

#[derive(Clone, Copy, Debug)]
struct State {
    /// Canvas units -> physical pixels (includes the display scale).
    xform: Affine2,
    opacity: f32,
    blend: BlendMode,
    /// Clip rectangle in physical pixels: min.xy, max.xy.
    clip: [f32; 4],
    /// Innermost shader mask, or `NONE`.
    mask: u32,
    wobble: Option<Wobble>,
    pixel_snap: bool,
    /// How many shader masks are nested at `mask`.
    mask_depth: u32,
    /// Text drawn now goes through the distance field (set under a scaled
    /// world anchor, where every label would otherwise need its own
    /// rasterised glyphs).
    field_text: bool,
}

#[derive(Clone, Copy, Debug)]
struct ClipNode {
    record: MaskRecord,
    parent: u32,
    /// Slot in the page being filled, or `NONE`.
    slot: u32,
}

/// The paint, clip and texture decisions shared by every instance of one
/// draw call.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Resolved {
    pub color: [f32; 4],
    pub paint: [f32; 4],
    /// The linear part of the map from the instance's local space to the
    /// gradient's own, columns first: radial and sweep gradients are
    /// evaluated through it, so they stay true under any transform.
    pub matrix: [f32; 4],
    pub clip: [f32; 4],
    pub flags: [u32; 2],
}

/// One analytic primitive before the state stack is applied.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Prim {
    pub kind: u32,
    pub flags: u32,
    pub rect: [f32; 4],
    pub pad: f32,
    pub stroke: f32,
    pub shape0: [f32; 4],
    pub shape1: [f32; 4],
    pub extra: [f32; 4],
    pub uv: [f32; 4],
    pub color2: [f32; 4],
    /// Primitive-local -> canvas units (a rigid frame).
    pub frame: Affine2,
    pub texture: TextureRef,
}

impl Prim {
    pub(crate) const fn new(kind: u32, rect: [f32; 4]) -> Self {
        Self {
            kind,
            flags: 0,
            rect,
            pad: 0.0,
            stroke: 0.0,
            shape0: [0.0; 4],
            shape1: [0.0; 4],
            extra: [0.0; 4],
            uv: [0.0, 0.0, 1.0, 1.0],
            color2: [0.0; 4],
            frame: Affine2::IDENTITY,
            texture: TextureRef::None,
        }
    }
}

/// One frame of 2D drawing, recorded in painter's order.
///
/// Call [`Canvas::begin_frame`], draw, then hand the canvas to a
/// [`CanvasRenderer`](crate::CanvasRenderer). Every buffer is kept between
/// frames: a frame that draws what the last one drew allocates nothing.
#[derive(Debug)]
pub struct Canvas {
    size: Vec2,
    scale: f32,
    origin: [f32; 2],
    instances: Vec<u8>,
    instance_count: u32,
    /// Triangle corners of the strokes composited once, read by the
    /// cells' fragment stage.
    cells: Vec<u8>,
    batches: Vec<Batch>,
    pages: Vec<u8>,
    ramp_keys: Vec<u64>,
    mask_count: u32,
    clip_nodes: Vec<ClipNode>,
    mask_chain: Vec<u32>,
    state: State,
    stack: Vec<State>,
    stats: CanvasStats,
    pub(crate) tess: Tessellator,
    pub(crate) scratch_path: Path,
    pub(crate) text: TextState,
    pub(crate) masks: MaskAtlas,
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn premultiply(color: Color, mode: BlendMode, opacity: f32) -> [f32; 4] {
    if mode == BlendMode::Premultiplied {
        [
            color.r * opacity,
            color.g * opacity,
            color.b * opacity,
            color.a * opacity,
        ]
    } else {
        let a = color.a * opacity;
        [color.r * a, color.g * a, color.b * a, a]
    }
}

fn fnv(key: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *key ^= u64::from(*byte);
        *key = key.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

pub(crate) fn ordered(rect: Rect) -> [f32; 4] {
    [
        rect.min.x.min(rect.max.x),
        rect.min.y.min(rect.max.y),
        rect.min.x.max(rect.max.x),
        rect.min.y.max(rect.max.y),
    ]
}

fn stroke_growth(stroke: &Stroke) -> f32 {
    match stroke.align {
        StrokeAlign::Center => stroke.width * 0.5,
        StrokeAlign::Inside => 0.0,
        StrokeAlign::Outside => stroke.width,
    }
}

impl Canvas {
    /// An empty canvas of zero size; call [`Self::begin_frame`] before drawing.
    #[must_use]
    pub fn new() -> Self {
        let mut canvas = Self {
            size: Vec2::ZERO,
            scale: 1.0,
            origin: [0.0; 2],
            instances: Vec::new(),
            instance_count: 0,
            cells: Vec::new(),
            batches: Vec::new(),
            pages: Vec::new(),
            ramp_keys: Vec::new(),
            mask_count: 0,
            clip_nodes: Vec::new(),
            mask_chain: Vec::new(),
            state: State {
                xform: Affine2::IDENTITY,
                opacity: 1.0,
                blend: BlendMode::Alpha,
                clip: [0.0; 4],
                mask: NONE,
                wobble: None,
                pixel_snap: false,
                mask_depth: 0,
                field_text: false,
            },
            stack: Vec::new(),
            stats: CanvasStats::default(),
            tess: Tessellator::default(),
            scratch_path: Path::new(),
            text: TextState::default(),
            masks: MaskAtlas::default(),
        };
        // A zero-sized frame: anything drawn before the first real
        // `begin_frame` is clipped away rather than recorded into nothing.
        canvas.begin_frame(Vec2::ZERO, 1.0);
        canvas
    }

    /// Start a frame: forget every recorded draw and reset the state stack.
    ///
    /// `size` is the canvas size in logical pixels and `scale` the number
    /// of physical pixels per logical pixel (the display scale). The
    /// target the frame is rendered into should be `size * scale` pixels.
    pub fn begin_frame(&mut self, size: Vec2, scale: f32) {
        self.begin_frame_at(size, scale, Vec2::ZERO);
    }

    /// [`Self::begin_frame`] for a canvas drawn through a viewport that
    /// does not start at the target's top-left corner (a split-screen
    /// view, a panel of an editor): `origin` is where the canvas's own
    /// top-left sits in the target, in physical pixels. Draw the frame
    /// with that viewport.
    pub fn begin_frame_at(&mut self, size: Vec2, scale: f32, origin: Vec2) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        self.size = size;
        self.scale = scale;
        self.origin = [origin.x, origin.y];
        self.instances.clear();
        self.instance_count = 0;
        self.cells.clear();
        self.batches.clear();
        self.pages.clear();
        self.clip_nodes.clear();
        self.stack.clear();
        self.stats = CanvasStats::default();
        self.state = State {
            xform: Affine2::from_scale(Vec2::new(scale, scale)),
            opacity: 1.0,
            blend: BlendMode::Alpha,
            clip: [0.0, 0.0, size.x * scale, size.y * scale],
            mask: NONE,
            wobble: None,
            pixel_snap: false,
            mask_depth: 0,
            field_text: false,
        };
        self.text.begin_frame();
        self.masks.begin_frame();
        self.new_page();
    }

    /// The canvas size in logical pixels.
    #[must_use]
    pub fn size(&self) -> Vec2 {
        self.size
    }

    /// Physical pixels per logical pixel.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Where the canvas's top-left corner sits in its target, in physical
    /// pixels: zero unless the frame began with [`Self::begin_frame_at`].
    #[must_use]
    pub fn origin(&self) -> Vec2 {
        Vec2::new(self.origin[0], self.origin[1])
    }

    /// The canvas size in physical pixels.
    #[must_use]
    pub fn physical_size(&self) -> Vec2 {
        Vec2::new(self.size.x * self.scale, self.size.y * self.scale)
    }

    /// What the frame recorded so far costs.
    #[must_use]
    pub fn stats(&self) -> CanvasStats {
        let mut stats = self.stats;
        stats.primitives = self.instance_count;
        stats.vertices = self.instance_count.saturating_mul(6);
        let draws = self.batches.iter().filter(|b| b.count > 0).count();
        stats.draw_calls = u32::try_from(draws).unwrap_or(u32::MAX);
        stats
    }

    // ---- state stack -------------------------------------------------

    /// Remember the transform, clip, opacity, blend mode and wobble.
    pub fn save(&mut self) {
        self.stack.push(self.state);
    }

    /// Return to the state of the matching [`Self::save`]. Without one,
    /// nothing happens.
    pub fn restore(&mut self) {
        if let Some(state) = self.stack.pop() {
            self.state = state;
        }
    }

    /// The current transform, from drawing coordinates to logical canvas
    /// pixels.
    #[must_use]
    pub fn transform(&self) -> Affine2 {
        let inv = 1.0 / self.scale;
        Affine2::from_scale(Vec2::new(inv, inv)) * self.state.xform
    }

    /// Replace the current transform.
    pub fn set_transform(&mut self, transform: Affine2) {
        self.state.xform = Affine2::from_scale(Vec2::new(self.scale, self.scale)) * transform;
    }

    /// Apply `transform` inside the current one: it acts on what is drawn
    /// next before the current transform does.
    pub fn concat(&mut self, transform: Affine2) {
        self.state.xform *= transform;
    }

    /// Move the origin by `offset`.
    pub fn translate(&mut self, offset: Vec2) {
        self.concat(Affine2::from_translation(offset));
    }

    /// Rotate about the current origin (positive = clockwise on screen).
    pub fn rotate(&mut self, radians: f32) {
        self.concat(Affine2::from_rotation(radians));
    }

    /// Rotate about `pivot`.
    pub fn rotate_about(&mut self, radians: f32, pivot: Vec2) {
        self.concat(
            Affine2::from_translation(pivot)
                * Affine2::from_rotation(radians)
                * Affine2::from_translation(Vec2::new(-pivot.x, -pivot.y)),
        );
    }

    /// Scale about the current origin.
    pub fn scale_by(&mut self, factor: Vec2) {
        self.concat(Affine2::from_scale(factor));
    }

    /// The opacity every draw is multiplied by.
    #[must_use]
    pub fn opacity(&self) -> f32 {
        self.state.opacity
    }

    /// Replace the opacity (clamped to `0..=1`).
    pub fn set_opacity(&mut self, opacity: f32) {
        self.state.opacity = if opacity.is_nan() {
            0.0
        } else {
            opacity.clamp(0.0, 1.0)
        };
    }

    /// Multiply the current opacity by `opacity`; pair with
    /// [`Self::save`] / [`Self::restore`] to scope it.
    ///
    /// Opacity applies to each draw on its own: where two faded draws
    /// overlap, the lower one shows through the upper. To fade a group as
    /// one piece, render it into a target of its own and draw that as an
    /// image.
    pub fn push_opacity(&mut self, opacity: f32) {
        self.set_opacity(self.state.opacity * opacity);
    }

    /// How draws meet what is already in the target.
    #[must_use]
    pub fn blend(&self) -> BlendMode {
        self.state.blend
    }

    /// Change how the following draws meet the target.
    pub fn set_blend(&mut self, mode: BlendMode) {
        self.state.blend = mode;
    }

    /// The wobble applied to the edges of analytic shapes, if any.
    #[must_use]
    pub fn wobble(&self) -> Option<Wobble> {
        self.state.wobble
    }

    /// Give the edges of the following analytic shapes (rectangles,
    /// rounded rectangles, circles, ellipses, capsules, arcs) a hand-drawn
    /// wobble, or `None` to draw them true again.
    pub fn set_wobble(&mut self, wobble: Option<Wobble>) {
        self.state.wobble = wobble.filter(|w| w.amplitude > 0.0 && w.wavelength > 0.0);
    }

    /// Whether rectangle edges are rounded to whole physical pixels.
    #[must_use]
    pub fn pixel_snap(&self) -> bool {
        self.state.pixel_snap
    }

    /// Round the edges of the following rectangles, rounded rectangles,
    /// their strokes, straight horizontal and vertical lines and
    /// unrotated images to whole physical pixels, and stroke widths to
    /// whole pixels (at least one): crisp chrome at 125 % and 150 %
    /// display scales. Applies while the transform keeps rectangles
    /// axis-aligned; leave it off for things that move smoothly. Text is
    /// always placed on whole-pixel baselines.
    pub fn set_pixel_snap(&mut self, snap: bool) {
        self.state.pixel_snap = snap;
    }

    /// `[x0, y0, x1, y1]` with its edges on whole physical pixels, when
    /// snapping applies; a rectangle that is not empty keeps at least one
    /// pixel of each extent.
    pub(crate) fn snapped(&self, r: [f32; 4]) -> [f32; 4] {
        let m = self.state.xform.m();
        if !self.state.pixel_snap
            || !self.state.xform.is_axis_aligned()
            || m[0] == 0.0
            || m[3] == 0.0
        {
            return r;
        }
        let snap = |lo: f32, hi: f32, k: f32, t: f32| {
            let (a, b) = (lo * k + t, hi * k + t);
            let (a2, mut b2) = (a.round(), b.round());
            if a2 == b2 && a != b {
                b2 = if b > a { a2 + 1.0 } else { a2 - 1.0 };
            }
            ((a2 - t) / k, (b2 - t) / k)
        };
        let (x0, x1) = snap(r[0], r[2], m[0], m[4]);
        let (y0, y1) = snap(r[1], r[3], m[3], m[5]);
        [x0, y0, x1, y1]
    }

    /// A stroke width rounded to whole physical pixels (at least one),
    /// when snapping applies.
    fn snapped_width(&self, width: f32) -> f32 {
        let m = self.state.xform.m();
        let scale = m[0].abs();
        if !self.state.pixel_snap || !self.state.xform.is_axis_aligned() || scale == 0.0 {
            return width;
        }
        (width * scale).round().max(1.0) / scale
    }

    /// Intersect the clip with `rect`, given in the current transform.
    ///
    /// Under a translation or scale the clip stays a pixel rectangle;
    /// under a rotation or skew it becomes a shader mask with the same
    /// outline.
    pub fn clip_rect(&mut self, rect: Rect) {
        if self.state.xform.is_axis_aligned() {
            let r = ordered(rect);
            let a = self.state.xform.transform_point(Vec2::new(r[0], r[1]));
            let b = self.state.xform.transform_point(Vec2::new(r[2], r[3]));
            self.intersect_clip([a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)]);
        } else {
            self.clip_rounded_rect(rect, CornerRadii::ZERO);
        }
    }

    /// Intersect the clip with a rounded rectangle, anti-aliased in the
    /// shader. Masks nest; one draw honours the innermost
    /// [`MAX_CLIP_MASKS`].
    pub fn clip_rounded_rect(&mut self, rect: Rect, radii: impl Into<CornerRadii>) {
        let r = ordered(rect);
        let half = [0.5 * (r[2] - r[0]), 0.5 * (r[3] - r[1])];
        let center = Vec2::new(f32::midpoint(r[0], r[2]), f32::midpoint(r[1], r[3]));
        let to_device = self.state.xform * Affine2::from_translation(center);
        let Some(inverse) = to_device.inverse() else {
            self.state.clip = [0.0; 4];
            return;
        };
        let radii = radii.into().fitted(half[0] * 2.0, half[1] * 2.0);
        // Cull against the mask's bounding box as well.
        let mut lo = Vec2::splat(f32::INFINITY);
        let mut hi = Vec2::splat(f32::NEG_INFINITY);
        for corner in [
            Vec2::new(-half[0], -half[1]),
            Vec2::new(half[0], -half[1]),
            Vec2::new(half[0], half[1]),
            Vec2::new(-half[0], half[1]),
        ] {
            let p = to_device.transform_point(corner);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        self.intersect_clip([lo.x, lo.y, hi.x, hi.y]);
        if self.state.mask_depth as usize >= MAX_CLIP_MASKS {
            // Deeper than the shader walks: the bounding rectangle above
            // is all this clip contributes. Said once per frame.
            if self.stats.flattened_clips == 0 {
                renew_diag::warn!(
                    "canvas: more than {MAX_CLIP_MASKS} nested rounded clips; the deeper ones \
                     clip to their bounding rectangles"
                );
            }
            self.stats.flattened_clips += 1;
            return;
        }
        let scale = to_device.mean_scale();
        let index = u32::try_from(self.clip_nodes.len()).unwrap_or(NONE);
        if index == NONE {
            return;
        }
        self.state.mask_depth += 1;
        self.clip_nodes.push(ClipNode {
            record: MaskRecord {
                inverse: inverse.m(),
                half,
                radii: radii.to_array(),
                next: 0,
                unit: 1.0 / scale.max(1e-6),
            },
            parent: self.state.mask,
            slot: NONE,
        });
        self.state.mask = index;
    }

    /// The bounding box of the current clip in logical canvas pixels, or
    /// `None` when everything is clipped away.
    #[must_use]
    pub fn clip_bounds(&self) -> Option<Rect> {
        let c = self.state.clip;
        if c[2] <= c[0] || c[3] <= c[1] {
            return None;
        }
        let inv = 1.0 / self.scale;
        Some(Rect::from_min_max(
            Vec2::new(c[0] * inv, c[1] * inv),
            Vec2::new(c[2] * inv, c[3] * inv),
        ))
    }

    fn intersect_clip(&mut self, rect: [f32; 4]) {
        let c = &mut self.state.clip;
        c[0] = c[0].max(rect[0]);
        c[1] = c[1].max(rect[1]);
        c[2] = c[2].min(rect[2]);
        c[3] = c[3].min(rect[3]);
    }

    // ---- recording core ----------------------------------------------

    pub(crate) fn device_transform(&self) -> Affine2 {
        self.state.xform
    }

    pub(crate) fn current_opacity(&self) -> f32 {
        self.state.opacity
    }

    pub(crate) fn current_blend(&self) -> BlendMode {
        self.state.blend
    }

    /// Every recorded instance record, in draw order.
    pub(crate) fn instance_bytes(&self) -> &[u8] {
        &self.instances
    }

    /// The triangle corners the frame's stroke cells read.
    pub(crate) fn cell_bytes(&self) -> &[u8] {
        &self.cells
    }

    /// Every uniform page, back to back.
    pub(crate) fn all_page_bytes(&self) -> &[u8] {
        &self.pages
    }

    /// How many uniform pages the frame uses.
    pub(crate) fn page_count(&self) -> u32 {
        u32::try_from(self.pages.len() / PAGE_BYTES).unwrap_or(u32::MAX)
    }

    /// The frame's batches, in draw order (an empty one may trail).
    pub(crate) fn batches(&self) -> &[Batch] {
        &self.batches
    }

    fn compositing(&self) -> Compositing {
        match self.state.blend {
            BlendMode::Multiply => Compositing::Multiply,
            BlendMode::Screen => Compositing::Screen,
            BlendMode::Alpha | BlendMode::Premultiplied | BlendMode::Additive => Compositing::Over,
        }
    }

    fn current_page(&self) -> u32 {
        self.page_count().saturating_sub(1)
    }

    fn new_page(&mut self) {
        let start = self.pages.len();
        self.pages.resize(start + PAGE_BYTES, 0);
        let physical = self.physical_size();
        if let Some(page) = self.pages.get_mut(start..) {
            write_viewport(page, physical.x, physical.y, self.origin);
        }
        self.ramp_keys.clear();
        self.mask_count = 0;
        for node in &mut self.clip_nodes {
            node.slot = NONE;
        }
        self.new_batch();
    }

    fn new_batch(&mut self) {
        let compositing = self.compositing();
        let page = self.current_page();
        if let Some(last) = self.batches.last_mut()
            && last.count == 0
        {
            // Never drawn into: reuse it rather than leaving a hole.
            last.textures = [TextureRef::None; 3];
            last.page = page;
            last.compositing = compositing;
            last.first = self.instance_count;
            last.bounds = EMPTY_BOUNDS;
            return;
        }
        self.batches.push(Batch {
            first: self.instance_count,
            count: 0,
            textures: [TextureRef::None; 3],
            page,
            compositing,
            bounds: EMPTY_BOUNDS,
        });
    }

    fn texture_slot(&mut self, texture: TextureRef) -> Option<u32> {
        if texture == TextureRef::None {
            return Some(0);
        }
        let batch = self.batches.last_mut()?;
        for (slot, held) in (0u32..).zip(&mut batch.textures) {
            if *held == texture {
                return Some(slot);
            }
            if *held == TextureRef::None {
                *held = texture;
                return Some(slot);
            }
        }
        None
    }

    fn ramp_slot(&mut self, stops: &GradientStops) -> Option<u32> {
        let mode = self.state.blend;
        let mut offsets = [2.0f32; 8];
        let mut colors = [[0.0f32; 4]; 8];
        let list = stops.as_slice();
        let mut last = [0.0f32; 4];
        for ((offset, color), stop) in offsets.iter_mut().zip(colors.iter_mut()).zip(list) {
            *offset = stop.offset;
            last = if stops.is_srgb() {
                // Stored display-encoded: the shader blends the encoded
                // values and decodes the result.
                let straight = if mode == BlendMode::Premultiplied && stop.color.a > 1e-6 {
                    let k = 1.0 / stop.color.a;
                    [stop.color.r * k, stop.color.g * k, stop.color.b * k]
                } else {
                    [stop.color.r, stop.color.g, stop.color.b]
                };
                let a = stop.color.a;
                [
                    renew_math::linear_to_srgb(straight[0]) * a,
                    renew_math::linear_to_srgb(straight[1]) * a,
                    renew_math::linear_to_srgb(straight[2]) * a,
                    a,
                ]
            } else {
                premultiply(stop.color, mode, 1.0)
            };
            *color = last;
        }
        for color in colors.iter_mut().skip(list.len()) {
            *color = last;
        }
        let mut bytes = [0u8; RAMP_BYTES];
        let (words, _) = bytes.as_chunks_mut::<4>();
        for (word, value) in words
            .iter_mut()
            .zip(offsets.iter().chain(colors.iter().flatten()))
        {
            *word = value.to_le_bytes();
        }
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        fnv(&mut key, &bytes);
        let page_start = self.current_page() as usize * PAGE_BYTES;
        let mut slot = 0u32;
        for held in &self.ramp_keys {
            if *held == key {
                let at = page_start + RAMP_BASE + slot as usize * RAMP_BYTES;
                if self.pages.get(at..at + RAMP_BYTES) == Some(&bytes[..]) {
                    return Some(slot);
                }
            }
            slot += 1;
        }
        if self.ramp_keys.len() >= RAMP_COUNT {
            return None;
        }
        self.ramp_keys.push(key);
        if let Some(page) = self.pages.get_mut(page_start..) {
            write_ramp(page, slot as usize, &offsets, &colors);
        }
        self.stats.gradients += 1;
        Some(slot)
    }

    fn mask_slot(&mut self, node: u32) -> Option<u32> {
        // The whole chain goes onto the page, however deep: a mask's link
        // to its parent must mean the same thing for every draw that
        // shares it. (The shader walks the innermost `MAX_CLIP_MASKS`.)
        let mut chain = core::mem::take(&mut self.mask_chain);
        chain.clear();
        let mut at = node;
        let mut missing = 0u32;
        while at != NONE {
            let Some(held) = self.clip_nodes.get(at as usize) else {
                break;
            };
            chain.push(at);
            if held.slot == NONE {
                missing += 1;
            }
            at = held.parent;
        }
        let mut found = None;
        if self.mask_count + missing <= MASK_COUNT as u32 {
            let page_start = self.current_page() as usize * PAGE_BYTES;
            let mut next = 0u32;
            for index in chain.iter().rev() {
                let free = self.mask_count;
                let Some(held) = self.clip_nodes.get_mut(*index as usize) else {
                    continue;
                };
                if held.slot == NONE {
                    held.slot = free;
                    let mut record = held.record;
                    record.next = next;
                    if let Some(page) = self.pages.get_mut(page_start..) {
                        write_mask(page, free as usize, &record);
                    }
                    self.mask_count += 1;
                    self.stats.clip_masks += 1;
                }
                next = held.slot + 1;
            }
            found = next.checked_sub(1);
        }
        self.mask_chain = chain;
        found
    }

    /// Whether a device-space box touches the clip rectangle.
    pub(crate) fn visible(&self, lo: Vec2, hi: Vec2) -> bool {
        let c = self.state.clip;
        c[2] > c[0] && c[3] > c[1] && hi.x > c[0] && hi.y > c[1] && lo.x < c[2] && lo.y < c[3]
    }

    /// The clip rectangle in physical pixels: x0, y0, x1, y1.
    pub(crate) fn clip_px(&self) -> [f32; 4] {
        self.state.clip
    }

    /// Whether text drawn now goes through the distance field.
    pub(crate) fn field_text(&self) -> bool {
        self.state.field_text
    }

    pub(crate) fn set_field_text(&mut self, on: bool) {
        self.state.field_text = on;
    }

    pub(crate) fn count_mask(&mut self) {
        self.stats.masks += 1;
    }

    /// Note a fill the mask atlas had no room for; said once per frame.
    pub(crate) fn count_dropped_fill(&mut self) {
        if self.stats.dropped_fills == 0 {
            renew_diag::warn!(
                "canvas: the path mask atlas is full; some fills are not drawn this frame"
            );
        }
        self.stats.dropped_fills += 1;
    }

    /// Note a fill drawn from a mask of reduced resolution because the
    /// atlas was full; said once per frame.
    pub(crate) fn count_degraded_fill(&mut self) {
        if self.stats.degraded_fills == 0 {
            renew_diag::warn!(
                "canvas: the path mask atlas is full; some fills are drawn at reduced resolution this frame"
            );
        }
        self.stats.degraded_fills += 1;
    }

    /// Note a glyph neither atlas could hold; said once per frame.
    pub(crate) fn count_dropped_glyph(&mut self) {
        if self.stats.dropped_glyphs == 0 {
            renew_diag::warn!(
                "canvas: the glyph atlases are full; some glyphs are not drawn this frame"
            );
        }
        self.stats.dropped_glyphs += 1;
    }

    pub(crate) fn count_clamped_effect(&mut self) {
        self.stats.clamped_effects += 1;
    }

    /// Record a primitive whose bounds are already in physical pixels.
    pub(crate) fn push_device(&mut self, prim: &Prim, paint: &Paint) {
        let Some(inverse) = self.state.xform.inverse() else {
            return;
        };
        // Drawn through `push`, the primitive's frame is multiplied by the
        // device transform; a frame that undoes it leaves device pixels.
        let mut prim = *prim;
        prim.frame = inverse;
        self.push(&prim, paint);
    }

    /// Note a draw dropped for lying outside the clip.
    pub(crate) fn count_culled(&mut self) {
        self.stats.culled += 1;
    }

    /// Settle the batch, texture slot, gradient ramp and clip mask for one
    /// draw. `frame` maps the instance's local space to canvas units.
    pub(crate) fn resolve(
        &mut self,
        paint: &Paint,
        frame: &Affine2,
        texture: TextureRef,
    ) -> Resolved {
        let compositing = self.compositing();
        if self
            .batches
            .last()
            .is_none_or(|b| b.compositing != compositing)
        {
            self.new_batch();
        }
        let stops = match paint {
            Paint::Solid(_) => None,
            Paint::Linear(g) => Some(&g.stops),
            Paint::Radial(g) => Some(&g.stops),
            Paint::Sweep(g) => Some(&g.stops),
        };
        let mut texture_slot = 0;
        let mut ramp = 0;
        let mut mask = 0;
        // A full batch or page is replaced and the draw settled again; the
        // second round always fits, the third is a formality.
        for _ in 0..3 {
            let Some(slot) = self.texture_slot(texture) else {
                self.new_batch();
                continue;
            };
            texture_slot = slot;
            if let Some(stops) = stops {
                let Some(slot) = self.ramp_slot(stops) else {
                    self.new_page();
                    continue;
                };
                ramp = slot;
            }
            if self.state.mask != NONE {
                let Some(slot) = self.mask_slot(self.state.mask) else {
                    self.new_page();
                    continue;
                };
                mask = slot + 1;
            }
            break;
        }

        let opacity = self.state.opacity;
        let mut flags = 0u32;
        let mut geometry = [0.0f32; 4];
        let color = match paint {
            Paint::Solid(color) => premultiply(*color, self.state.blend, opacity),
            Paint::Linear(g) => {
                let dir = Vec2::new(g.end.x - g.start.x, g.end.y - g.start.y);
                let len2 = dir.x * dir.x + dir.y * dir.y;
                let k = if len2 > 1e-12 { 1.0 / len2 } else { 0.0 };
                let m = frame.m();
                // t(p) = dot(dir, frame(p) - start) / |dir|^2, as a row.
                geometry = [
                    (m[0] * dir.x + m[1] * dir.y) * k,
                    (m[2] * dir.x + m[3] * dir.y) * k,
                    (dir.x * (m[4] - g.start.x) + dir.y * (m[5] - g.start.y)) * k,
                    0.0,
                ];
                flags |= (PAINT_LINEAR << PAINT_SHIFT) | spread_bits(g.spread);
                [opacity; 4]
            }
            Paint::Radial(g) => {
                let center = frame
                    .inverse()
                    .map_or(g.center, |inv| inv.transform_point(g.center));
                let radius = if g.radius > 1e-6 { g.radius } else { 1e-6 };
                geometry = [center.x, center.y, 1.0 / radius, 0.0];
                flags |= (PAINT_RADIAL << PAINT_SHIFT) | spread_bits(g.spread);
                [opacity; 4]
            }
            Paint::Sweep(g) => {
                let center = frame
                    .inverse()
                    .map_or(g.center, |inv| inv.transform_point(g.center));
                geometry = [center.x, center.y, g.start, 0.0];
                flags |= PAINT_SWEEP << PAINT_SHIFT;
                [opacity; 4]
            }
        };
        if self.state.blend == BlendMode::Additive {
            flags |= FLAG_ADDITIVE;
        }
        let clip = self.state.clip;
        if let Some(batch) = self.batches.last_mut() {
            let b = &mut batch.bounds;
            *b = [
                b[0].min(clip[0]),
                b[1].min(clip[1]),
                b[2].max(clip[2]),
                b[3].max(clip[3]),
            ];
        }
        if stops.is_some_and(GradientStops::is_srgb) {
            flags |= FLAG_RAMP_SRGB;
        }
        let m = frame.m();
        Resolved {
            color,
            paint: geometry,
            matrix: [m[0], m[1], m[2], m[3]],
            clip: self.state.clip,
            flags: [flags, ramp | (mask << 8) | (texture_slot << 16)],
        }
    }

    pub(crate) fn count_instances(&mut self, count: u32) {
        self.instance_count += count;
        if let Some(batch) = self.batches.last_mut() {
            batch.count += count;
        }
    }

    /// Record one analytic primitive under the current state.
    pub(crate) fn push(&mut self, prim: &Prim, paint: &Paint) {
        let xform = self.state.xform * prim.frame;
        if xform.determinant().abs() < 1e-12 || self.state.opacity <= 0.0 {
            return;
        }
        let mut prim = *prim;
        if let Some(wobble) = self.state.wobble
            && prim.kind <= KIND_ARC
        {
            prim.flags |= FLAG_WOBBLE;
            prim.extra = [wobble.amplitude, 1.0 / wobble.wavelength, wobble.seed, 0.0];
            prim.pad += wobble.amplitude;
        }
        let reach = prim.pad * xform.max_scale() + 1.5;
        let mut lo = Vec2::splat(f32::INFINITY);
        let mut hi = Vec2::splat(f32::NEG_INFINITY);
        let r = prim.rect;
        for corner in [
            Vec2::new(r[0], r[1]),
            Vec2::new(r[2], r[1]),
            Vec2::new(r[2], r[3]),
            Vec2::new(r[0], r[3]),
        ] {
            let p = xform.transform_point(corner);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if !self.visible(
            Vec2::new(lo.x - reach, lo.y - reach),
            Vec2::new(hi.x + reach, hi.y + reach),
        ) {
            self.stats.culled += 1;
            return;
        }
        let resolved = self.resolve(paint, &prim.frame, prim.texture);
        if resolved.color == [0.0; 4] {
            return;
        }
        // A gradient's matrix rides in whichever group this kind leaves
        // free: the first shape group for distance-field glyphs (whose
        // second colour is their outline), the second colour otherwise.
        let gradient = resolved.flags[0] & (3 << PAINT_SHIFT) != 0;
        let (shape0, color2) = match (gradient, prim.kind == KIND_SDF_GLYPH) {
            (true, true) => (resolved.matrix, prim.color2),
            (true, false) => (prim.shape0, resolved.matrix),
            (false, _) => (prim.shape0, prim.color2),
        };
        Instance {
            rect: prim.rect,
            xform: xform.m(),
            pad: prim.pad,
            stroke: prim.stroke,
            shape0,
            shape1: prim.shape1,
            color: resolved.color,
            color2,
            uv: prim.uv,
            extra: prim.extra,
            paint: resolved.paint,
            clip: resolved.clip,
            flags: [
                prim.kind | prim.flags | resolved.flags[0],
                resolved.flags[1],
            ],
        }
        .write(&mut self.instances);
        self.count_instances(1);
    }

    /// Record tessellated triangles given in physical pixels. `half_width`
    /// is the strip half width the triangles' distance values refer to.
    pub(crate) fn push_device_triangles(&mut self, tris: &[Tri], half_width: f32, paint: &Paint) {
        if tris.is_empty() || self.state.opacity <= 0.0 {
            return;
        }
        let Some(to_canvas) = self.state.xform.inverse() else {
            return;
        };
        let resolved = self.resolve(paint, &to_canvas, TextureRef::None);
        if resolved.color == [0.0; 4] {
            return;
        }
        let mut instance = Instance::EMPTY;
        // One colour for all three corners; the second colour group
        // carries the gradient's matrix instead.
        instance.color = resolved.color;
        instance.color2 = resolved.matrix;
        instance.paint = resolved.paint;
        instance.clip = resolved.clip;
        instance.flags = [
            KIND_TRIANGLE | FLAG_FLAT | resolved.flags[0],
            resolved.flags[1],
        ];
        self.instances.reserve(tris.len() * INSTANCE_STRIDE);
        for tri in tris {
            let [a, b, c] = tri.v;
            instance.rect = [a.x, a.y, b.x, b.y];
            instance.shape0 = [c.x, c.y, c.end, 0.0];
            instance.shape1 = [a.s, b.s, c.s, half_width];
            instance.uv = [a.end, 0.0, b.end, 0.0];
            instance.write(&mut self.instances);
        }
        let count = u32::try_from(tris.len()).unwrap_or(u32::MAX);
        self.count_instances(count);
        self.stats.triangles += count;
    }

    /// Record a stroke's triangles (physical pixels) as screen cells that
    /// composite it once (`cells.rs`). False when the stroke is too dense
    /// for that, or the frame's cell buffer is full; nothing is recorded
    /// then and the caller draws the triangles plainly.
    pub(crate) fn push_stroke_cells(
        &mut self,
        tris: &[Tri],
        half_width: f32,
        paint: &Paint,
        binner: &mut Binner,
    ) -> bool {
        if tris.is_empty() || self.state.opacity <= 0.0 {
            return true;
        }
        // The pixels the clip leaves inside the canvas, whole.
        let clip = self.state.clip;
        let size = self.physical_size();
        let limit = |v: f32| v.max(0.0).min(16_384.0);
        let region = [
            limit(clip[0]).floor() as i32,
            limit(clip[1]).floor() as i32,
            limit(clip[2].min(size.x)).ceil() as i32,
            limit(clip[3].min(size.y)).ceil() as i32,
        ];
        if !binner.bin(tris, region) {
            return false;
        }
        let corners: usize = binner.leaves.iter().map(|c| c.len as usize * 3).sum();
        if self.cells.len() / CELL_CORNER_BYTES + corners > MAX_CELL_CORNERS {
            return false;
        }
        if binner.leaves.is_empty() {
            self.stats.culled += 1;
            return true;
        }
        let Some(to_canvas) = self.state.xform.inverse() else {
            return true;
        };
        let resolved = self.resolve(paint, &to_canvas, TextureRef::None);
        if resolved.color == [0.0; 4] {
            return true;
        }
        let mut instance = Instance::EMPTY;
        instance.color = resolved.color;
        instance.color2 = resolved.matrix;
        instance.paint = resolved.paint;
        instance.clip = resolved.clip;
        // Cells tile the stroke exactly: no anti-aliasing margin, which
        // would let neighbours overlap.
        instance.flags = [
            KIND_CELL | FLAG_NO_PAD | resolved.flags[0],
            resolved.flags[1],
        ];
        self.cells.reserve(corners * CELL_CORNER_BYTES);
        for cell in &binner.leaves {
            // Below MAX_CELL_CORNERS: exact as a float.
            let first = (self.cells.len() / CELL_CORNER_BYTES) as f32;
            for index in binner.indices(cell) {
                let Some(t) = tris.get(*index as usize) else {
                    continue;
                };
                for v in t.v {
                    for value in [v.x, v.y, v.s, v.end] {
                        self.cells.extend_from_slice(&value.to_le_bytes());
                    }
                }
            }
            instance.rect = cell.rect.map(|v| v as f32);
            instance.shape0 = [first, cell.len as f32, half_width, 0.0];
            instance.write(&mut self.instances);
        }
        let count = u32::try_from(binner.leaves.len()).unwrap_or(u32::MAX);
        self.count_instances(count);
        self.stats.triangles += u32::try_from(tris.len()).unwrap_or(u32::MAX);
        true
    }

    /// Record a triangle or convex quadrilateral (three or four corners in
    /// physical pixels), covered exactly in the fragment stage.
    pub(crate) fn push_convex(&mut self, corners: &[Vec2], paint: &Paint) {
        let (Some(first), Some(last)) = (corners.first(), corners.last()) else {
            return;
        };
        if self.state.opacity <= 0.0 || !(3..=4).contains(&corners.len()) {
            return;
        }
        let mut lo = *first;
        let mut hi = *first;
        for p in corners {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        if !self.visible(
            Vec2::new(lo.x - 1.0, lo.y - 1.0),
            Vec2::new(hi.x + 1.0, hi.y + 1.0),
        ) {
            self.stats.culled += 1;
            return;
        }
        let Some(to_canvas) = self.state.xform.inverse() else {
            return;
        };
        let resolved = self.resolve(paint, &to_canvas, TextureRef::None);
        if resolved.color == [0.0; 4] {
            return;
        }
        let fourth = corners.get(3).unwrap_or(last);
        let mut instance = Instance::EMPTY;
        instance.rect = [lo.x, lo.y, hi.x, hi.y];
        instance.shape0 = [corners[0].x, corners[0].y, corners[1].x, corners[1].y];
        instance.shape1 = [corners[2].x, corners[2].y, fourth.x, fourth.y];
        instance.color = resolved.color;
        instance.color2 = resolved.matrix;
        instance.paint = resolved.paint;
        instance.clip = resolved.clip;
        instance.flags = [KIND_CONVEX | resolved.flags[0], resolved.flags[1]];
        instance.write(&mut self.instances);
        self.count_instances(1);
    }

    /// Note a stroke drawn as plain triangles because it was too dense to
    /// composite once.
    pub(crate) fn count_dense_stroke(&mut self) {
        self.stats.dense_strokes += 1;
    }

    /// Record one vertex-coloured triangle in canvas units.
    pub(crate) fn push_mesh_triangle(
        &mut self,
        resolved: &Resolved,
        positions: [Vec2; 3],
        uvs: [Vec2; 3],
        colors: [[f32; 4]; 3],
        texture: Option<bool>,
    ) {
        let mut instance = Instance::EMPTY;
        instance.xform = self.state.xform.m();
        let [a, b, c] = positions;
        instance.rect = [a.x, a.y, b.x, b.y];
        instance.shape1 = [0.0, 0.0, 0.0, 0.5];
        instance.color = colors[0];
        instance.color2 = colors[1];
        instance.extra = colors[2];
        instance.clip = resolved.clip;
        let mut flags = KIND_TRIANGLE | resolved.flags[0];
        if let Some(premultiplied) = texture {
            flags |= FLAG_TEXTURED;
            if premultiplied {
                flags |= FLAG_PREMULTIPLIED;
            }
            instance.shape0 = [c.x, c.y, uvs[2].x, uvs[2].y];
            instance.uv = [uvs[0].x, uvs[0].y, uvs[1].x, uvs[1].y];
        } else {
            // No open ends: keep the end ramp saturated.
            instance.shape0 = [c.x, c.y, 1.0e4, 0.0];
            instance.uv = [1.0e4, 0.0, 1.0e4, 0.0];
        }
        instance.flags = [flags, resolved.flags[1]];
        instance.write(&mut self.instances);
        self.count_instances(1);
        self.stats.triangles += 1;
    }

    // ---- analytic shapes ---------------------------------------------

    fn round_box(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        stroke: Option<&Stroke>,
        paint: &Paint,
    ) {
        let mut r = ordered(rect);
        let mut radii = radii;
        let mut width = 0.0;
        let mut dashes = None;
        if let Some(stroke) = stroke {
            if stroke.width.is_nan() || stroke.width <= 0.0 {
                return;
            }
            let grow = stroke_growth(stroke);
            let analytic_dash = stroke.dash.as_ref().and_then(|dash| {
                let square = radii.to_array().iter().all(|r| !(*r > 0.0));
                let mitred = stroke.join == LineJoin::Miter
                    && stroke.miter_limit >= core::f32::consts::SQRT_2;
                if square && mitred {
                    self.dash_pattern(dash, self.state.xform.mean_scale())
                } else {
                    None
                }
            });
            if (stroke.dash.is_some() && analytic_dash.is_none()) || stroke.join == LineJoin::Bevel
            {
                // The centre line of the aligned stroke, as a path.
                let shift = grow - stroke.width * 0.5;
                let mut path = core::mem::take(&mut self.scratch_path);
                path.clear();
                path.rounded_rect(
                    Rect::from_min_max(
                        Vec2::new(r[0] - shift, r[1] - shift),
                        Vec2::new(r[2] + shift, r[3] + shift),
                    ),
                    radii.grown(shift),
                );
                self.stroke_path(&path, *stroke, *paint);
                self.scratch_path = path;
                return;
            }
            r = self.snapped([r[0] - grow, r[1] - grow, r[2] + grow, r[3] + grow]);
            radii = if stroke.join == LineJoin::Round {
                let round = |v: f32| (v.max(0.0) + grow).max(0.0);
                CornerRadii::new(
                    round(radii.top_left),
                    round(radii.top_right),
                    round(radii.bottom_right),
                    round(radii.bottom_left),
                )
            } else {
                radii.grown(grow)
            };
            width = self.snapped_width(stroke.width);
            dashes = analytic_dash;
        } else {
            r = self.snapped(r);
        }
        let w = r[2] - r[0];
        let h = r[3] - r[1];
        if w.is_nan() || h.is_nan() || w <= 0.0 || h <= 0.0 {
            return;
        }
        let mut prim = Prim::new(KIND_ROUND_BOX, r);
        prim.stroke = width;
        prim.shape0 = [0.5 * w, 0.5 * h, 0.0, 0.0];
        prim.shape1 = radii.fitted(w, h).to_array();
        if let Some(pattern) = dashes {
            // Cut along the centre line, clockwise from its top-left
            // corner, as the outline path would be.
            prim.flags |= FLAG_DASHED;
            prim.extra = pattern;
        }
        self.push(&prim, paint);
    }

    /// Fill a rectangle.
    pub fn fill_rect(&mut self, rect: Rect, paint: impl Into<Paint>) {
        self.round_box(rect, CornerRadii::ZERO, None, &paint.into());
    }

    /// Stroke a rectangle's outline.
    pub fn stroke_rect(&mut self, rect: Rect, stroke: impl Into<Stroke>, paint: impl Into<Paint>) {
        self.round_box(rect, CornerRadii::ZERO, Some(&stroke.into()), &paint.into());
    }

    /// Fill a rectangle with rounded corners.
    pub fn fill_rounded_rect(
        &mut self,
        rect: Rect,
        radii: impl Into<CornerRadii>,
        paint: impl Into<Paint>,
    ) {
        self.round_box(rect, radii.into(), None, &paint.into());
    }

    /// Stroke the outline of a rectangle with rounded corners.
    pub fn stroke_rounded_rect(
        &mut self,
        rect: Rect,
        radii: impl Into<CornerRadii>,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.round_box(rect, radii.into(), Some(&stroke.into()), &paint.into());
    }

    /// Fill a rounded rectangle and draw a border just inside its edge.
    pub fn bordered_rect(
        &mut self,
        rect: Rect,
        radii: impl Into<CornerRadii>,
        fill: impl Into<Paint>,
        border_width: f32,
        border: impl Into<Paint>,
    ) {
        let radii = radii.into();
        self.round_box(rect, radii, None, &fill.into());
        if border_width > 0.0 {
            let stroke = Stroke::new(border_width).align(StrokeAlign::Inside);
            self.round_box(rect, radii, Some(&stroke), &border.into());
        }
    }

    /// Fill a circle.
    pub fn fill_circle(&mut self, center: Vec2, radius: f32, paint: impl Into<Paint>) {
        self.ellipse(center, Vec2::new(radius, radius), None, &paint.into());
    }

    /// Stroke a circle's outline.
    pub fn stroke_circle(
        &mut self,
        center: Vec2,
        radius: f32,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.ellipse(
            center,
            Vec2::new(radius, radius),
            Some(&stroke.into()),
            &paint.into(),
        );
    }

    /// Fill an axis-aligned ellipse.
    pub fn fill_ellipse(&mut self, center: Vec2, radii: Vec2, paint: impl Into<Paint>) {
        self.ellipse(center, radii, None, &paint.into());
    }

    /// Stroke an axis-aligned ellipse's outline.
    pub fn stroke_ellipse(
        &mut self,
        center: Vec2,
        radii: Vec2,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.ellipse(center, radii, Some(&stroke.into()), &paint.into());
    }

    fn ellipse(&mut self, center: Vec2, radii: Vec2, stroke: Option<&Stroke>, paint: &Paint) {
        let mut rx = radii.x.abs();
        let mut ry = radii.y.abs();
        let mut width = 0.0;
        if let Some(stroke) = stroke {
            if stroke.width.is_nan() || stroke.width <= 0.0 {
                return;
            }
            let grow = stroke_growth(stroke);
            // A band between two ellipses is not of even width, so only a
            // circle is stroked analytically; an ellipse proper is stroked
            // along its outline like any path.
            let eccentric = (rx - ry).abs() > 1e-4 * rx.max(ry);
            if stroke.dash.is_some() || eccentric {
                let shift = grow - stroke.width * 0.5;
                let mut path = core::mem::take(&mut self.scratch_path);
                path.clear();
                path.ellipse(center, Vec2::new(rx + shift, ry + shift));
                self.stroke_path(&path, *stroke, *paint);
                self.scratch_path = path;
                return;
            }
            rx += grow;
            ry += grow;
            width = stroke.width;
        }
        if rx.is_nan() || ry.is_nan() || rx <= 0.0 || ry <= 0.0 {
            return;
        }
        let rect = [center.x - rx, center.y - ry, center.x + rx, center.y + ry];
        let circle = (rx - ry).abs() <= 1e-4 * rx.max(ry);
        let mut prim = Prim::new(if circle { KIND_ROUND_BOX } else { KIND_ELLIPSE }, rect);
        prim.stroke = width;
        prim.shape0 = [rx, ry, 0.0, 0.0];
        if circle {
            prim.shape1 = [rx.min(ry); 4];
        }
        self.push(&prim, paint);
    }

    /// The frame whose X axis runs from `a` to `b`, origin at the midpoint,
    /// and the segment's length; `None` for a zero-length segment.
    fn segment_frame(a: Vec2, b: Vec2) -> Option<(Affine2, f32)> {
        let d = Vec2::new(b.x - a.x, b.y - a.y);
        let len = (d.x * d.x + d.y * d.y).sqrt();
        if len.is_nan() || len <= 1e-9 {
            return None;
        }
        let (c, s) = (d.x / len, d.y / len);
        let mid = Vec2::new(f32::midpoint(a.x, b.x), f32::midpoint(a.y, b.y));
        Some((Affine2::frame(c, s, mid), len))
    }

    /// Fill a capsule: every point within `radius` of the segment `a`-`b`.
    pub fn fill_capsule(&mut self, a: Vec2, b: Vec2, radius: f32, paint: impl Into<Paint>) {
        self.capsule(a, b, radius, None, &paint.into());
    }

    /// Stroke a capsule's outline.
    pub fn stroke_capsule(
        &mut self,
        a: Vec2,
        b: Vec2,
        radius: f32,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        self.capsule(a, b, radius, Some(&stroke.into()), &paint.into());
    }

    fn capsule(&mut self, a: Vec2, b: Vec2, radius: f32, stroke: Option<&Stroke>, paint: &Paint) {
        let mut radius = radius.abs();
        let mut width = 0.0;
        if let Some(stroke) = stroke {
            if stroke.width.is_nan() || stroke.width <= 0.0 {
                return;
            }
            radius += stroke_growth(stroke);
            width = stroke.width;
        }
        if radius.is_nan() || radius <= 0.0 {
            return;
        }
        let (frame, len) = Self::segment_frame(a, b).unwrap_or((Affine2::from_translation(a), 0.0));
        let hx = 0.5 * len + radius;
        let mut prim = Prim::new(KIND_ROUND_BOX, [-hx, -radius, hx, radius]);
        prim.frame = frame;
        prim.stroke = width;
        prim.shape0 = [hx, radius, 0.0, 0.0];
        prim.shape1 = [radius; 4];
        self.push(&prim, paint);
    }

    /// Draw the segment `a`-`b` with a stroke style (width, caps, dashes).
    pub fn line(&mut self, a: Vec2, b: Vec2, stroke: impl Into<Stroke>, paint: impl Into<Paint>) {
        let stroke = stroke.into();
        let paint = paint.into();
        if stroke.width.is_nan() || stroke.width <= 0.0 {
            return;
        }
        if let Some(dash) = &stroke.dash {
            if !self.dashed_rule(a, b, &stroke, dash, &paint) {
                self.stroke_points(&[a, b], false, &stroke, &paint);
            }
            return;
        }
        if self.state.pixel_snap && stroke.cap != LineCap::Round && (a.x == b.x || a.y == b.y) {
            // A straight rule: the rectangle it covers, on whole pixels.
            let width = self.snapped_width(stroke.width);
            let half = width * 0.5;
            let reach = if stroke.cap == LineCap::Square {
                half
            } else {
                0.0
            };
            let (grow_x, grow_y) = if a.y == b.y {
                (reach, half)
            } else {
                (half, reach)
            };
            self.round_box(
                Rect::from_min_max(
                    Vec2::new(a.x.min(b.x) - grow_x, a.y.min(b.y) - grow_y),
                    Vec2::new(a.x.max(b.x) + grow_x, a.y.max(b.y) + grow_y),
                ),
                CornerRadii::ZERO,
                None,
                &paint,
            );
            return;
        }
        let half = stroke.width * 0.5;
        let Some((frame, len)) = Self::segment_frame(a, b) else {
            // A point: only round and square caps leave a mark.
            match stroke.cap {
                LineCap::Butt => {}
                LineCap::Round => self.fill_circle(a, half, paint),
                LineCap::Square => self.fill_rect(
                    Rect::from_min_max(
                        Vec2::new(a.x - half, a.y - half),
                        Vec2::new(a.x + half, a.y + half),
                    ),
                    paint,
                ),
            }
            return;
        };
        let hx = match stroke.cap {
            LineCap::Butt => 0.5 * len,
            LineCap::Round | LineCap::Square => 0.5 * len + half,
        };
        let mut prim = Prim::new(KIND_ROUND_BOX, [-hx, -half, hx, half]);
        prim.frame = frame;
        prim.shape0 = [hx, half, 0.0, 0.0];
        if stroke.cap == LineCap::Round {
            prim.shape1 = [half; 4];
        }
        self.push(&prim, &paint);
    }

    /// A dashed straight line with butt ends and a dash-and-gap pattern,
    /// drawn as one instance that the fragment stage cuts into dashes:
    /// however long the line, it costs one instance, and what is off
    /// screen costs nothing. False (nothing drawn) when the stroke needs
    /// the tessellated path: other caps, a longer pattern, a wobble, or
    /// dashes finer than two physical pixels, which would shimmer.
    fn dashed_rule(
        &mut self,
        a: Vec2,
        b: Vec2,
        stroke: &Stroke,
        dash: &Dash,
        paint: &Paint,
    ) -> bool {
        if stroke.cap != LineCap::Butt {
            return false;
        }
        let Some((frame, len)) = Self::segment_frame(a, b) else {
            return false;
        };
        // Physical pixels per canvas unit along the line.
        let (pa, pb) = (
            self.state.xform.transform_point(a),
            self.state.xform.transform_point(b),
        );
        let along = (pb.x - pa.x).hypot(pb.y - pa.y) / len;
        let Some(pattern) = self.dash_pattern(dash, along) else {
            return false;
        };
        let half = stroke.width * 0.5;
        let hx = 0.5 * len;
        let mut prim = Prim::new(KIND_ROUND_BOX, [-hx, -half, hx, half]);
        prim.frame = frame;
        prim.shape0 = [hx, half, 0.0, 0.0];
        prim.flags |= FLAG_DASHED;
        prim.extra = pattern;
        self.push(&prim, paint);
        true
    }

    /// The instance data of a dash pattern the fragment stage can cut:
    /// one dash and one gap, both positive, with a period of at least two
    /// physical pixels at `pixels_per_unit` (finer would shimmer), and no
    /// wobble. `[dash, gap, phase, 0]` in canvas units, or `None`.
    fn dash_pattern(&self, dash: &Dash, pixels_per_unit: f32) -> Option<[f32; 4]> {
        let &[on, off] = dash.pattern() else {
            return None;
        };
        let period = on + off;
        // Written so that a NaN anywhere refuses.
        if self.state.wobble.is_some()
            || !(on > 0.0 && off > 0.0 && period.is_finite() && period * pixels_per_unit >= 2.0)
        {
            return None;
        }
        let phase = if dash.offset.is_finite() {
            dash.offset.rem_euclid(period)
        } else {
            0.0
        };
        Some([on, off, phase, 0.0])
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one private funnel for the three public arc shapes"
    )]
    fn ring_sector(
        &mut self,
        center: Vec2,
        inner: f32,
        outer: f32,
        start: f32,
        sweep: f32,
        round_caps: bool,
        paint: &Paint,
    ) {
        if outer.is_nan() || outer <= 0.0 || outer <= inner || sweep == 0.0 || !sweep.is_finite() {
            return;
        }
        let inner = inner.max(0.0);
        let full = sweep.abs() >= core::f32::consts::TAU - 1e-5;
        let half = if full {
            core::f32::consts::PI
        } else {
            sweep.abs() * 0.5
        };
        let mid = start + sweep * 0.5;
        let mut prim = Prim::new(KIND_ARC, [-outer, -outer, outer, outer]);
        prim.frame = Affine2::from_translation(center) * Affine2::from_rotation(mid);
        prim.shape0 = [inner, outer, half.sin(), half.cos()];
        if full {
            prim.flags |= FLAG_FULL_CIRCLE;
        }
        if round_caps {
            prim.flags |= FLAG_ROUND_CAPS;
        }
        self.push(&prim, paint);
    }

    /// Stroke a circular arc starting at angle `start` and sweeping
    /// `sweep` radians (positive = clockwise on screen).
    pub fn stroke_arc(
        &mut self,
        center: Vec2,
        radius: f32,
        start: f32,
        sweep: f32,
        stroke: impl Into<Stroke>,
        paint: impl Into<Paint>,
    ) {
        let stroke = stroke.into();
        let paint = paint.into();
        if stroke.width.is_nan() || stroke.width <= 0.0 || radius.is_nan() || radius <= 0.0 {
            return;
        }
        let full = sweep.abs() >= core::f32::consts::TAU - 1e-5;
        if stroke.dash.is_some() || (stroke.cap == LineCap::Square && !full) {
            let mut path = core::mem::take(&mut self.scratch_path);
            path.clear();
            path.arc(center, radius, start, sweep);
            self.stroke_path(&path, stroke, paint);
            self.scratch_path = path;
            return;
        }
        let half = stroke.width * 0.5;
        self.ring_sector(
            center,
            radius - half,
            radius + half,
            start,
            sweep,
            stroke.cap == LineCap::Round,
            &paint,
        );
    }

    /// Fill a pie slice: the sector of a disc from angle `start` sweeping
    /// `sweep` radians.
    pub fn fill_pie(
        &mut self,
        center: Vec2,
        radius: f32,
        start: f32,
        sweep: f32,
        paint: impl Into<Paint>,
    ) {
        self.ring_sector(center, 0.0, radius, start, sweep, false, &paint.into());
    }

    /// Fill part of a ring between two radii, with flat ends: a radial
    /// progress bar.
    pub fn fill_ring(
        &mut self,
        center: Vec2,
        inner_radius: f32,
        outer_radius: f32,
        start: f32,
        sweep: f32,
        paint: impl Into<Paint>,
    ) {
        self.ring_sector(
            center,
            inner_radius.min(outer_radius),
            inner_radius.max(outer_radius),
            start,
            sweep,
            false,
            &paint.into(),
        );
    }

    /// The soft shadow a rounded rectangle casts. Draw it before the
    /// rectangle itself.
    pub fn drop_shadow(&mut self, rect: Rect, radii: impl Into<CornerRadii>, shadow: &Shadow) {
        let r = ordered(rect);
        let spread = shadow.spread;
        let r = [
            r[0] + shadow.offset.x - spread,
            r[1] + shadow.offset.y - spread,
            r[2] + shadow.offset.x + spread,
            r[3] + shadow.offset.y + spread,
        ];
        let w = r[2] - r[0];
        let h = r[3] - r[1];
        if w.is_nan() || h.is_nan() || w <= 0.0 || h <= 0.0 {
            return;
        }
        let radii = radii.into().grown(spread).fitted(w, h);
        let sigma = shadow.blur.max(0.0) * 0.5;
        let paint = Paint::Solid(shadow.color);
        let scale = self.state.xform.mean_scale().max(1e-6);
        if sigma * scale < 0.05 && !shadow.knockout {
            let mut prim = Prim::new(KIND_ROUND_BOX, r);
            prim.shape0 = [0.5 * w, 0.5 * h, 0.0, 0.0];
            prim.shape1 = radii.to_array();
            self.push(&prim, &paint);
            return;
        }
        let sigma = sigma.max(0.05 / scale);
        let mut prim = Prim::new(KIND_SHADOW, r);
        prim.pad = 4.0 * sigma;
        prim.shape0 = [0.5 * w, 0.5 * h, 0.0, 0.0];
        prim.shape1 = radii.to_array();
        prim.extra = [shadow.offset.x, shadow.offset.y, spread, sigma];
        if shadow.knockout {
            prim.flags |= FLAG_KNOCKOUT;
        }
        self.push(&prim, &paint);
    }

    /// A soft shadow falling inside a rounded rectangle from its edges.
    /// Draw it after the rectangle's fill.
    pub fn inner_shadow(&mut self, rect: Rect, radii: impl Into<CornerRadii>, shadow: &Shadow) {
        let r = ordered(rect);
        let w = r[2] - r[0];
        let h = r[3] - r[1];
        if w.is_nan() || h.is_nan() || w <= 0.0 || h <= 0.0 {
            return;
        }
        let scale = self.state.xform.mean_scale().max(1e-6);
        let sigma = (shadow.blur.max(0.0) * 0.5).max(0.05 / scale);
        let mut prim = Prim::new(KIND_SHADOW, r);
        prim.flags |= FLAG_INNER;
        prim.shape0 = [0.5 * w, 0.5 * h, 0.0, 0.0];
        prim.shape1 = radii.into().fitted(w, h).to_array();
        prim.extra = [shadow.offset.x, shadow.offset.y, shadow.spread, sigma];
        self.push(&prim, &Paint::Solid(shadow.color));
    }
}

fn spread_bits(spread: GradientSpread) -> u32 {
    let bits = match spread {
        GradientSpread::Pad => 0,
        GradientSpread::Repeat => 1,
        GradientSpread::Reflect => 2,
    };
    bits << SPREAD_SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{LinearGradient, RadialGradient};

    fn frame() -> Canvas {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(400.0, 300.0), 2.0);
        canvas
    }

    fn image(index: u32) -> ImageId {
        ImageId {
            index,
            generation: 0,
            premultiplied: false,
        }
    }

    #[test]
    fn shapes_gradients_clips_and_additive_share_one_batch() {
        let mut canvas = frame();
        let rect = Rect::from_xywh(10.0, 10.0, 100.0, 50.0);
        canvas.fill_rect(rect, Color::RED);
        canvas.fill_rounded_rect(
            rect,
            8.0,
            LinearGradient::vertical(rect, Color::RED, Color::BLUE),
        );
        canvas.save();
        canvas.clip_rounded_rect(rect, 8.0);
        canvas.set_blend(BlendMode::Additive);
        canvas.fill_circle(
            Vec2::new(40.0, 40.0),
            20.0,
            RadialGradient::new(Vec2::new(40.0, 40.0), 20.0, Color::WHITE, Color::BLACK),
        );
        canvas.restore();
        canvas.stroke_rect(rect, 2.0, Color::WHITE);
        let stats = canvas.stats();
        assert_eq!(stats.draw_calls, 1, "{stats:?}");
        assert_eq!(stats.primitives, 4);
        assert_eq!(stats.vertices, 24);
        assert_eq!((stats.gradients, stats.clip_masks), (2, 1));
    }

    #[test]
    fn a_fourth_texture_and_a_multiply_draw_each_start_a_batch() {
        let mut canvas = frame();
        let dest = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
        let options = crate::ImageOptions::default();
        for index in 0..3 {
            canvas.image(image(index), dest, &options);
        }
        canvas.image(image(1), dest, &options);
        assert_eq!(canvas.stats().draw_calls, 1);
        canvas.image(image(3), dest, &options);
        assert_eq!(canvas.stats().draw_calls, 2);
        canvas.set_blend(BlendMode::Multiply);
        canvas.fill_rect(dest, Color::GRAY);
        canvas.set_blend(BlendMode::Alpha);
        canvas.fill_rect(dest, Color::GRAY);
        assert_eq!(canvas.stats().draw_calls, 4);
        let kinds: Vec<Compositing> = canvas.batches().iter().map(|b| b.compositing).collect();
        assert_eq!(
            kinds,
            [
                Compositing::Over,
                Compositing::Over,
                Compositing::Multiply,
                Compositing::Over
            ]
        );
    }

    #[test]
    fn identical_ramps_are_shared_and_a_full_page_starts_another() {
        let mut canvas = frame();
        let rect = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        for _ in 0..10 {
            canvas.fill_rect(
                rect,
                LinearGradient::vertical(rect, Color::RED, Color::BLUE),
            );
        }
        assert_eq!(canvas.stats().gradients, 1);
        assert_eq!(canvas.page_count(), 1);
        for i in 0..(RAMP_COUNT as u32) {
            let shade = Color::rgb(i as f32 / 100.0, 0.5, 0.5);
            canvas.fill_rect(rect, LinearGradient::vertical(rect, shade, Color::BLACK));
        }
        assert_eq!(canvas.page_count(), 2);
        assert_eq!(canvas.stats().draw_calls, 2);
        assert_eq!(canvas.all_page_bytes().len(), 2 * PAGE_BYTES);
        let last = canvas.batches().last().unwrap();
        assert_eq!((last.page, last.count), (1, 1));
    }

    #[test]
    fn a_mask_chain_follows_its_draw_onto_a_new_page() {
        let mut canvas = frame();
        let rect = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
        canvas.clip_rounded_rect(rect, 20.0);
        canvas.clip_rounded_rect(rect.inset(10.0), 10.0);
        canvas.fill_rect(rect, Color::RED);
        assert_eq!(canvas.stats().clip_masks, 2);
        // Fill the first page's ramps; the next gradient moves to page two
        // and must take both masks with it.
        for i in 0..=(RAMP_COUNT as u32) {
            let shade = Color::rgb(0.5, i as f32 / 100.0, 0.5);
            canvas.fill_rect(rect, LinearGradient::vertical(rect, shade, Color::BLACK));
        }
        assert_eq!(canvas.page_count(), 2);
        assert_eq!(canvas.stats().clip_masks, 4);
    }

    #[test]
    fn draws_outside_the_clip_or_before_a_frame_record_nothing() {
        let mut idle = Canvas::new();
        idle.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        assert_eq!(idle.stats().primitives, 0);

        let mut canvas = frame();
        canvas.fill_circle(Vec2::new(-100.0, 50.0), 20.0, Color::RED);
        canvas.save();
        canvas.clip_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));
        canvas.fill_rect(Rect::from_xywh(60.0, 0.0, 10.0, 10.0), Color::RED);
        canvas.fill_rect(Rect::from_xywh(40.0, 0.0, 30.0, 10.0), Color::RED);
        canvas.restore();
        canvas.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::TRANSPARENT);
        // A mesh wholly off the canvas records none of its triangles.
        let off = [
            crate::MeshVertex::new(Vec2::new(-90.0, 0.0), Color::RED),
            crate::MeshVertex::new(Vec2::new(-50.0, 0.0), Color::RED),
            crate::MeshVertex::new(Vec2::new(-50.0, 40.0), Color::RED),
        ];
        canvas.mesh(&off, &[0, 1, 2, 0, 2, 1], None);
        let stats = canvas.stats();
        assert_eq!((stats.primitives, stats.culled), (1, 3), "{stats:?}");
        assert_eq!(
            canvas.clip_bounds(),
            Some(Rect::from_xywh(0.0, 0.0, 400.0, 300.0))
        );
    }

    #[test]
    fn pixel_snap_puts_edges_on_whole_physical_pixels() {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(400.0, 300.0), 1.5);
        // 10.3 * 1.5 = 15.45 -> 15; 50.4 * 1.5 = 75.6 -> 76.
        assert_eq!(
            canvas.snapped([10.3, 10.3, 50.4, 50.4]),
            [10.3, 10.3, 50.4, 50.4]
        );
        canvas.set_pixel_snap(true);
        let r = canvas.snapped([10.3, 10.3, 50.4, 50.4]);
        for (edge, pixels) in r.iter().zip([15.0f32, 15.0, 76.0, 76.0]) {
            assert!((edge * 1.5 - pixels).abs() < 1e-4, "{r:?}");
        }
        // A sliver keeps one pixel; a stroke is never thinner than one.
        let thin = canvas.snapped([10.0, 10.0, 10.1, 20.0]);
        assert!(((thin[2] - thin[0]) * 1.5 - 1.0).abs() < 1e-4, "{thin:?}");
        assert!((canvas.snapped_width(0.2) * 1.5 - 1.0).abs() < 1e-5);
        assert!((canvas.snapped_width(1.0) * 1.5 - 2.0).abs() < 1e-5);
        // Under a rotation nothing is snapped.
        canvas.rotate(0.3);
        assert_eq!(
            canvas.snapped([10.3, 10.3, 50.4, 50.4]),
            [10.3, 10.3, 50.4, 50.4]
        );
    }

    #[test]
    fn save_and_restore_bracket_transform_clip_and_opacity() {
        let mut canvas = frame();
        canvas.save();
        canvas.translate(Vec2::new(10.0, 20.0));
        canvas.push_opacity(0.5);
        canvas.push_opacity(0.5);
        canvas.clip_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
        assert!((canvas.opacity() - 0.25).abs() < 1e-6);
        assert_eq!(
            canvas.clip_bounds(),
            Some(Rect::from_xywh(10.0, 20.0, 100.0, 100.0))
        );
        let moved = canvas.transform().transform_point(Vec2::ZERO);
        assert!((moved.x - 10.0).abs() < 1e-5 && (moved.y - 20.0).abs() < 1e-5);
        canvas.restore();
        canvas.restore();
        assert!((canvas.opacity() - 1.0).abs() < 1e-6);
        assert_eq!(canvas.transform(), Affine2::IDENTITY);
    }

    /// The instance bytes `draw` records on a fresh 100 x 100 frame at
    /// display scale one.
    fn recorded(draw: impl FnOnce(&mut Canvas)) -> Vec<u8> {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(100.0, 100.0), 1.0);
        draw(&mut canvas);
        canvas.instance_bytes().to_vec()
    }

    fn tri(points: [(f32, f32); 3]) -> Tri {
        let corner = |(x, y): (f32, f32)| crate::tess::TriVertex {
            x,
            y,
            s: 0.0,
            end: 1.0,
        };
        Tri {
            v: points.map(corner),
        }
    }

    #[test]
    fn a_default_canvas_is_a_new_one_and_draws_nothing_before_its_frame() {
        let mut canvas = Canvas::default();
        assert_eq!(canvas.size(), Vec2::ZERO);
        assert_eq!(canvas.clip_bounds(), None);
        canvas.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        assert_eq!(canvas.stats().primitives, 0);
        assert_eq!(canvas.instance_bytes(), []);
    }

    #[test]
    fn blend_wobble_and_pixel_snap_read_back_and_restore_with_the_state() {
        let mut canvas = frame();
        assert_eq!(canvas.blend(), BlendMode::Alpha);
        assert_eq!(canvas.wobble(), None);
        assert!(!canvas.pixel_snap());
        canvas.save();
        let wobble = Wobble::new(1.5, 20.0, 3.0);
        canvas.set_blend(BlendMode::Screen);
        canvas.set_wobble(Some(wobble));
        canvas.set_pixel_snap(true);
        assert_eq!(canvas.blend(), BlendMode::Screen);
        assert_eq!(canvas.wobble(), Some(wobble));
        assert!(canvas.pixel_snap());
        canvas.restore();
        assert_eq!(canvas.blend(), BlendMode::Alpha);
        assert_eq!(canvas.wobble(), None);
        assert!(!canvas.pixel_snap());
    }

    #[test]
    fn an_srgb_ramp_under_premultiplied_blending_stores_the_straight_colour() {
        let rect = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let ramp = |canvas: &mut Canvas, mode: BlendMode, from: Color| {
            canvas.set_blend(mode);
            canvas.fill_rect(
                rect,
                LinearGradient::vertical(rect, from, Color::WHITE).in_srgb(),
            );
            let at = RAMP_BASE + 32;
            canvas.all_page_bytes()[at..at + 16].to_vec()
        };
        let mut straight = frame();
        let mut premultiplied = frame();
        let half = ramp(
            &mut straight,
            BlendMode::Alpha,
            Color::rgba(0.5, 0.5, 0.5, 0.5),
        );
        let same = ramp(
            &mut premultiplied,
            BlendMode::Premultiplied,
            Color::rgba(0.25, 0.25, 0.25, 0.5),
        );
        assert_eq!(half, same);
        let red = f32::from_le_bytes(half[0..4].try_into().unwrap());
        let want = renew_math::linear_to_srgb(0.5) * 0.5;
        assert!((red - want).abs() < 1e-6, "{red} vs {want}");
    }

    #[test]
    fn a_ramp_whose_key_matches_but_whose_bytes_differ_takes_a_new_slot() {
        let mut canvas = frame();
        let rect = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let gradient = LinearGradient::vertical(rect, Color::RED, Color::BLUE);
        canvas.fill_rect(rect, gradient);
        assert_eq!(canvas.stats().gradients, 1);
        // What a hash collision looks like: the slot holding the key no
        // longer holds the ramp it names. Sharing it would draw the wrong
        // colours, so the ramp is written again.
        canvas.pages[RAMP_BASE..RAMP_BASE + RAMP_BYTES].fill(0);
        canvas.fill_rect(rect, gradient);
        assert_eq!(canvas.stats().gradients, 2);
        assert_eq!(canvas.ramp_keys.len(), 2);
        assert_eq!(canvas.ramp_keys[0], canvas.ramp_keys[1]);
    }

    #[test]
    fn device_draws_under_a_collapsed_transform_record_nothing() {
        let mut canvas = recorded_canvas();
        canvas.scale_by(Vec2::ZERO);
        let paint = Paint::Solid(Color::WHITE);
        canvas.push_device(&Prim::new(KIND_ROUND_BOX, [0.0, 0.0, 8.0, 8.0]), &paint);
        canvas.push_device_triangles(&[tri([(0.0, 0.0), (8.0, 0.0), (0.0, 8.0)])], 0.5, &paint);
        let square = [
            Vec2::new(1.0, 1.0),
            Vec2::new(9.0, 1.0),
            Vec2::new(9.0, 9.0),
            Vec2::new(1.0, 9.0),
        ];
        canvas.push_convex(&square, &paint);
        let mut binner = Binner::default();
        let tris = [tri([(1.0, 1.0), (9.0, 1.0), (1.0, 9.0)])];
        assert!(canvas.push_stroke_cells(&tris, 0.5, &paint, &mut binner));
        assert_eq!(canvas.instance_bytes(), []);
        assert_eq!(canvas.cell_bytes(), []);
        assert_eq!(canvas.stats().triangles, 0);
    }

    fn recorded_canvas() -> Canvas {
        let mut canvas = Canvas::new();
        canvas.begin_frame(Vec2::new(100.0, 100.0), 1.0);
        canvas
    }

    #[test]
    fn device_triangles_need_triangles_opacity_and_colour() {
        let tris = [tri([(1.0, 1.0), (9.0, 1.0), (1.0, 9.0)])];
        let white = Paint::Solid(Color::WHITE);
        let mut canvas = recorded_canvas();
        canvas.push_device_triangles(&[], 0.5, &white);
        canvas.push_device_triangles(&tris, 0.5, &Paint::Solid(Color::TRANSPARENT));
        canvas.save();
        canvas.set_opacity(0.0);
        canvas.push_device_triangles(&tris, 0.5, &white);
        canvas.restore();
        assert_eq!(canvas.stats().triangles, 0);
        canvas.push_device_triangles(&tris, 0.5, &white);
        assert_eq!(canvas.stats().triangles, 1);
        assert_eq!(canvas.instance_bytes().len(), INSTANCE_STRIDE);
    }

    #[test]
    fn a_convex_draw_needs_three_or_four_visible_corners_and_a_colour() {
        let white = Paint::Solid(Color::WHITE);
        let corners = |n: usize, at: f32| -> Vec<Vec2> {
            [(0.0, 0.0), (8.0, 0.0), (8.0, 8.0), (0.0, 8.0), (4.0, 12.0)]
                .iter()
                .take(n)
                .map(|&(x, y)| Vec2::new(x + at, y + at))
                .collect()
        };
        let mut canvas = recorded_canvas();
        canvas.push_convex(&[], &white);
        canvas.push_convex(&corners(2, 10.0), &white);
        canvas.push_convex(&corners(5, 10.0), &white);
        canvas.push_convex(&corners(4, 10.0), &Paint::Solid(Color::TRANSPARENT));
        assert_eq!(canvas.instance_bytes(), []);
        canvas.push_convex(&corners(4, 500.0), &white);
        assert_eq!(canvas.stats().culled, 1);
        canvas.push_convex(&corners(3, 10.0), &white);
        assert_eq!(canvas.instance_bytes().len(), INSTANCE_STRIDE);
        // A triangle repeats its last corner as the fourth.
        let shape1: Vec<f32> = canvas.instance_bytes()[64..80]
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(shape1, [18.0, 18.0, 18.0, 18.0]);
    }

    #[test]
    fn stroke_cells_refuse_a_pile_too_dense_or_a_full_cell_buffer() {
        let white = Paint::Solid(Color::WHITE);
        let mut binner = Binner::default();
        // Thousands of triangles over one smallest cell: per-pixel search
        // would be too slow, so the caller is told to draw them plainly.
        let pile = vec![tri([(1.0, 1.0), (6.0, 1.0), (1.0, 6.0)]); 3000];
        let mut canvas = recorded_canvas();
        assert!(!canvas.push_stroke_cells(&pile, 0.5, &white, &mut binner));
        assert_eq!(canvas.instance_bytes(), []);
        // A frame whose cell buffer is full takes no more.
        canvas.cells.resize(MAX_CELL_CORNERS * CELL_CORNER_BYTES, 0);
        let one = [tri([(1.0, 1.0), (9.0, 1.0), (1.0, 9.0)])];
        assert!(!canvas.push_stroke_cells(&one, 0.5, &white, &mut binner));
        assert_eq!(canvas.instance_bytes(), []);
        canvas.begin_frame(Vec2::new(100.0, 100.0), 1.0);
        assert!(canvas.push_stroke_cells(&one, 0.5, &white, &mut binner));
        assert_eq!(canvas.instance_bytes().len(), INSTANCE_STRIDE);
        assert_eq!(canvas.cell_bytes().len(), 3 * CELL_CORNER_BYTES);
    }

    #[test]
    fn degraded_and_dropped_fills_are_counted_each_time_and_reset_by_a_frame() {
        let mut canvas = recorded_canvas();
        for _ in 0..2 {
            canvas.count_degraded_fill();
            canvas.count_dropped_fill();
        }
        let stats = canvas.stats();
        assert_eq!((stats.degraded_fills, stats.dropped_fills), (2, 2));
        canvas.begin_frame(Vec2::new(100.0, 100.0), 1.0);
        let stats = canvas.stats();
        assert_eq!((stats.degraded_fills, stats.dropped_fills), (0, 0));
    }

    #[test]
    fn a_snapped_straight_rule_is_the_rectangle_it_covers() {
        let square = Stroke::new(2.0).cap(LineCap::Square);
        let across = recorded(|c| {
            c.set_pixel_snap(true);
            c.line(
                Vec2::new(10.0, 10.0),
                Vec2::new(30.0, 10.0),
                square,
                Color::WHITE,
            );
        });
        let want = recorded(|c| {
            c.set_pixel_snap(true);
            c.fill_rect(Rect::from_xywh(9.0, 9.0, 22.0, 2.0), Color::WHITE);
        });
        assert_eq!(across, want);
        let down = recorded(|c| {
            c.set_pixel_snap(true);
            c.line(
                Vec2::new(20.0, 10.0),
                Vec2::new(20.0, 30.0),
                2.0,
                Color::WHITE,
            );
        });
        let want = recorded(|c| {
            c.set_pixel_snap(true);
            c.fill_rect(Rect::from_xywh(19.0, 10.0, 2.0, 20.0), Color::WHITE);
        });
        assert_eq!(down, want);
    }

    #[test]
    fn a_line_of_no_length_leaves_only_its_caps() {
        let at = Vec2::new(40.0, 40.0);
        let line =
            |cap: LineCap| recorded(|c| c.line(at, at, Stroke::new(6.0).cap(cap), Color::WHITE));
        assert_eq!(line(LineCap::Butt), []);
        assert_eq!(
            line(LineCap::Round),
            recorded(|c| c.fill_circle(at, 3.0, Color::WHITE))
        );
        assert_eq!(
            line(LineCap::Square),
            recorded(|c| c.fill_rect(Rect::from_xywh(37.0, 37.0, 6.0, 6.0), Color::WHITE))
        );
    }

    #[test]
    fn a_dash_offset_that_is_not_a_number_starts_the_pattern_at_zero() {
        let (a, b) = (Vec2::new(10.0, 50.0), Vec2::new(90.0, 50.0));
        let mut broken = Dash::simple(4.0, 4.0);
        broken.offset = f32::NAN;
        let nan = recorded(|c| c.line(a, b, Stroke::new(2.0).dash(broken), Color::WHITE));
        let zero = recorded(|c| {
            c.line(
                a,
                b,
                Stroke::new(2.0).dash(Dash::simple(4.0, 4.0)),
                Color::WHITE,
            );
        });
        assert_eq!(nan.len(), INSTANCE_STRIDE);
        assert_eq!(nan, zero);
    }
}
