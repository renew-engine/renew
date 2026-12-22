//! Sorted, batched world-space sprites: the opt-in path beside the
//! painter's-order renderer.
//!
//! A [`SpriteScene`] records a frame of sprites, each with a
//! [`SpriteDraw`] that says which texture it samples and where it sorts.
//! At `prepare` it sorts them (sort layer, order in the layer, the
//! layer's sort value, then push order), packs them into one per-frame
//! instance stream, and splits that stream into one instanced draw per
//! run of sprites that share a texture, blend mode, lighting flag and
//! view. Sprites outside their view are dropped at push time.

use renew_math::{Rect, Vec2};
use renew_rhi::{
    BindGroup, BufferWrite, Device, Draw, DrawList, Extent, ScissorRect, Stream, Viewport,
};

use crate::Render2dError;
use crate::camera::Camera2d;
use crate::fill::{Sprite, footprint};
use crate::light::Lighting2d;
use crate::sort::{RadixSort, key};
use crate::tiles::scissor_of;
use crate::world::{BlendMode, Renderer2d, TextureId, VIEW_PUSH_BYTES, WORLD_STRIDE, f32_bytes};

/// Lanes of one world-path record (see `world.vert`).
const LANES: usize = WORLD_STRIDE / 4;

/// How many views a scene can hold at once.
pub const MAX_VIEWS: usize = 64;

/// How the sprites of one sort layer are ordered among themselves,
/// after their `order` and before their push order.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum LayerSort {
    /// By `order`, then push order: the painter's algorithm per order
    /// value. The default for every layer.
    #[default]
    Order,
    /// By the sort point's projection on an axis, smallest first:
    /// [`LayerSort::Y`] draws what stands higher on screen first, so
    /// what stands lower covers it (top-down and isometric games).
    Axis(Vec2),
    /// By each sprite's explicit [`SpriteDraw::depth`], smallest first.
    Depth,
}

impl LayerSort {
    /// Y-sorting: by the sort point's y, top of the screen first.
    pub const Y: Self = Self::Axis(Vec2::Y);
}

/// One of a scene's cameras. [`ViewId::MAIN`] is the camera the scene
/// began with; [`SpriteScene::add_view`] adds others (parallax layers,
/// screen-space sprites under an identity camera).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ViewId(u8);

impl ViewId {
    /// The camera given to [`SpriteScene::begin`].
    pub const MAIN: Self = Self(0);
}

/// How a sprite is drawn on the world path: which texture it samples,
/// where it sorts, how it blends, and whether light reaches it.
///
/// Cheap to copy and meant to be reused: one per kind of thing drawn,
/// passed with every [`Sprite`] of that kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteDraw {
    texture: TextureId,
    layer: i16,
    order: i16,
    depth: f32,
    sort_point: Option<Vec2>,
    blend: BlendMode,
    lit: bool,
    array_layer: u32,
    view: ViewId,
}

impl SpriteDraw {
    /// Sample `texture`, layer 0 of it, in sort layer 0 at order 0,
    /// blended over, unlit, in the main view.
    #[must_use]
    pub const fn new(texture: TextureId) -> Self {
        Self {
            texture,
            layer: 0,
            order: 0,
            depth: 0.0,
            sort_point: None,
            blend: BlendMode::Alpha,
            lit: false,
            array_layer: 0,
            view: ViewId::MAIN,
        }
    }

    /// The sort layer: lower layers draw first, whatever else differs.
    #[must_use]
    pub const fn layer(mut self, layer: i16) -> Self {
        self.layer = layer;
        self
    }

    /// The order inside the layer (a z-index): lower draws first.
    #[must_use]
    pub const fn order(mut self, order: i16) -> Self {
        self.order = order;
        self
    }

    /// The explicit sort value a [`LayerSort::Depth`] layer orders by.
    #[must_use]
    pub const fn depth(mut self, depth: f32) -> Self {
        self.depth = depth;
        self
    }

    /// The world point a [`LayerSort::Axis`] layer projects instead of
    /// the sprite's pivot (its feet, its base): the point at which the
    /// sprite meets the ground it stands on.
    #[must_use]
    pub const fn sort_point(mut self, point: Vec2) -> Self {
        self.sort_point = Some(point);
        self
    }

    /// How the sprite meets the target.
    #[must_use]
    pub const fn blend(mut self, blend: BlendMode) -> Self {
        self.blend = blend;
        self
    }

    /// Multiply the sprite by the light buffer (and, with a normal map,
    /// let it shape the light) when `lit`.
    #[must_use]
    pub const fn lit(mut self, lit: bool) -> Self {
        self.lit = lit;
        self
    }

    /// Sample layer `layer` of a texture array.
    #[must_use]
    pub const fn array_layer(mut self, layer: u32) -> Self {
        self.array_layer = layer;
        self
    }

    /// Draw through `view` instead of the main camera.
    #[must_use]
    pub const fn view(mut self, view: ViewId) -> Self {
        self.view = view;
        self
    }

    /// The texture this draws from.
    #[must_use]
    pub const fn texture(&self) -> TextureId {
        self.texture
    }
}

/// What the last `prepare` did, and what the pushes before it dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneStats {
    /// Sprites pushed since `begin`.
    pub pushed: u32,
    /// Sprites dropped at push because nothing of them was in view.
    pub culled: u32,
    /// Sprites dropped at prepare because their texture was removed or
    /// their view does not exist.
    pub skipped: u32,
    /// Sprites drawn.
    pub drawn: u32,
    /// Instanced draws in the main list.
    pub batches: u32,
    /// Instanced draws in the normal list.
    pub normal_batches: u32,
}

#[derive(Clone, Copy)]
struct ViewState {
    clip: [f32; 6],
    visible: Rect,
}

struct Batch {
    texture: TextureId,
    group: BindGroup,
    flags: u16,
    first: u32,
    count: u32,
}

/// The per-sprite flags that split batches: blend mode, lit, view.
fn flags(draw: &SpriteDraw) -> u16 {
    draw.blend.code() | (u16::from(draw.lit) << 3) | (u16::from(draw.view.0) << 8)
}

/// Sorted, batched world-space sprites for one view of one target.
///
/// Per frame: [`Self::begin`] with the camera and the view's size,
/// [`Self::push`] every sprite, [`Self::prepare`], then put
/// [`Self::draws`] in your colour pass, [`Self::normal_draws`] in the
/// lighting's normal pass, and [`Self::write`] in the frame's writes.
/// Every buffer is reused, so a steady frame allocates nothing.
pub struct SpriteScene {
    viewport: Vec2,
    origin: Vec2,
    sub_viewport: bool,
    snap: bool,
    views: Vec<ViewState>,
    layer_sorts: Vec<(i16, LayerSort)>,
    records: Vec<[f32; LANES]>,
    keys: Vec<u64>,
    items: Vec<u32>,
    textures: Vec<TextureId>,
    flags: Vec<u16>,
    sorter: RadixSort,
    batches: Vec<Batch>,
    stream: Stream,
    draws: DrawList,
    normal_draws: DrawList,
    stats: SceneStats,
}

impl SpriteScene {
    /// An empty scene. Its instance stream starts small and grows to
    /// the largest frame it is asked to draw.
    ///
    /// # Errors
    ///
    /// The rendering crate's error creating the stream.
    pub fn new(device: &Device) -> Result<Self, Render2dError> {
        Ok(Self {
            viewport: Vec2::ONE,
            origin: Vec2::ZERO,
            sub_viewport: false,
            snap: false,
            views: Vec::new(),
            layer_sorts: Vec::new(),
            records: Vec::new(),
            keys: Vec::new(),
            items: Vec::new(),
            textures: Vec::new(),
            flags: Vec::new(),
            sorter: RadixSort::default(),
            batches: Vec::new(),
            stream: device.create_stream(64 * 1024)?,
            draws: DrawList::new(),
            normal_draws: DrawList::new(),
            stats: SceneStats::default(),
        })
    }

    /// Start a frame seen by `camera` through a view of `viewport`
    /// target pixels covering the whole target: forget every sprite and
    /// every extra view.
    pub fn begin(&mut self, camera: &Camera2d, viewport: Vec2) {
        self.begin_at(camera, Rect::from_min_size(Vec2::ZERO, viewport));
        self.sub_viewport = false;
    }

    /// [`Self::begin`] for a view occupying `rect` (target pixels) of a
    /// larger target: split screen, a picture in picture. The draws
    /// carry that viewport and scissor.
    pub fn begin_at(&mut self, camera: &Camera2d, rect: Rect) {
        self.viewport = rect.size().max(Vec2::ONE);
        self.origin = rect.min;
        self.sub_viewport = true;
        self.views.clear();
        self.views.push(self.view_state(camera));
        self.records.clear();
        self.keys.clear();
        self.items.clear();
        self.textures.clear();
        self.flags.clear();
        self.stats = SceneStats::default();
    }

    /// Add a camera for this frame; sprites drawn with
    /// [`SpriteDraw::view`] set to the returned id are placed and culled
    /// by it. `None` past [`MAX_VIEWS`].
    pub fn add_view(&mut self, camera: &Camera2d) -> Option<ViewId> {
        if self.views.len() >= MAX_VIEWS {
            return None;
        }
        let id = u8::try_from(self.views.len()).ok()?;
        self.views.push(self.view_state(camera));
        Some(ViewId(id))
    }

    fn view_state(&self, camera: &Camera2d) -> ViewState {
        ViewState {
            clip: camera.clip_from_world(self.viewport),
            visible: camera.visible_rect(self.viewport),
        }
    }

    /// How sprites of sort layer `layer` order among themselves. Kept
    /// across frames; [`LayerSort::Order`] for layers never set.
    pub fn set_layer_sort(&mut self, layer: i16, sort: LayerSort) {
        match self
            .layer_sorts
            .binary_search_by_key(&layer, |entry| entry.0)
        {
            Ok(at) => self.layer_sorts[at].1 = sort,
            Err(at) => self.layer_sorts.insert(at, (layer, sort)),
        }
    }

    /// The sort a layer uses.
    #[must_use]
    pub fn layer_sort(&self, layer: i16) -> LayerSort {
        self.layer_sorts
            .binary_search_by_key(&layer, |entry| entry.0)
            .map_or(LayerSort::Order, |at| self.layer_sorts[at].1)
    }

    /// Move every sprite by less than a target pixel so its top-left
    /// corner lands on a whole pixel: pixel art stops shimmering under a
    /// moving camera, at the cost of sub-pixel motion. Kept across
    /// frames; off by default.
    pub fn set_pixel_snap(&mut self, on: bool) {
        self.snap = on;
    }

    /// Record `sprite`, in world units, drawn as `draw` says. Dropped
    /// here, and counted, when nothing of it is in its view.
    pub fn push(&mut self, draw: &SpriteDraw, sprite: &Sprite) {
        self.stats.pushed += 1;
        let Some(view) = self.views.get(usize::from(draw.view.0)) else {
            self.stats.skipped += 1;
            return;
        };
        // Texel UVs for now: the texture's size is applied at prepare,
        // where the renderer that knows it is at hand.
        let placed = footprint(
            sprite,
            Extent {
                width: 1,
                height: 1,
            },
        );
        let [a, b, c, d] = placed.corners;
        let min = a.min(b).min(c.min(d));
        let max = a.max(b).max(c.max(d));
        let visible = view.visible;
        if max.x < visible.min.x
            || max.y < visible.min.y
            || min.x > visible.max.x
            || min.y > visible.max.y
        {
            self.stats.culled += 1;
            return;
        }
        let value = match self.layer_sort(draw.layer) {
            LayerSort::Order => 0.0,
            LayerSort::Axis(axis) => {
                let point = draw.sort_point.unwrap_or_else(|| {
                    Vec2::new(
                        sprite.x + sprite.pivot[0] * sprite.width,
                        sprite.y + sprite.pivot[1] * sprite.height,
                    )
                });
                point.dot(axis)
            }
            LayerSort::Depth => draw.depth,
        };
        #[allow(
            clippy::cast_precision_loss,
            reason = "array layers are small; a layer past 2^24 samples the wrong one visibly"
        )]
        let layer = draw.array_layer as f32;
        self.records.push([
            a.x,
            a.y,
            b.x,
            b.y,
            c.x,
            c.y,
            d.x,
            d.y,
            placed.uv0.x,
            placed.uv0.y,
            placed.uv1.x,
            placed.uv1.y,
            sprite.tint[0],
            sprite.tint[1],
            sprite.tint[2],
            sprite.tint[3],
            sprite.saturation,
            sprite.flash,
            if draw.lit { 1.0 } else { 0.0 },
            layer,
            placed.smear_uv.x,
            placed.smear_uv.y,
        ]);
        self.keys.push(key(draw.layer, draw.order, value));
        self.textures.push(draw.texture);
        self.flags.push(flags(draw));
    }

    /// Sprites recorded since `begin` (after culling).
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether nothing survived culling since `begin`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Sort, pack and batch the frame, and build its draws: the colour
    /// draws sample `lighting`'s light buffer for lit sprites (one white
    /// texel without it), and the normal draws hold the lit sprites for
    /// `lighting`'s normal pass.
    ///
    /// # Errors
    ///
    /// The rendering crate's error growing the instance stream.
    pub fn prepare(
        &mut self,
        device: &Device,
        renderer: &Renderer2d,
        lighting: Option<&Lighting2d>,
    ) -> Result<(), Render2dError> {
        let n = self.records.len();
        // Sorting permutes the keys and indices together. Preserve those
        // pairs on a second prepare, appending only later pushes so that
        // ties keep their original painter's order.
        let first = u32::try_from(self.items.len()).unwrap_or(u32::MAX);
        self.items
            .extend(first..u32::try_from(n).unwrap_or(u32::MAX));
        self.sorter.sort(&mut self.keys, &mut self.items);

        self.stream.clear();
        self.batches.clear();
        let mut drawn = 0u32;
        let mut cached = None;
        for &item in &self.items {
            let i = item as usize;
            let texture = self.textures[i];
            let flags = self.flags[i];
            let (group, inverse) = match cached {
                Some((id, group, inverse)) if id == texture => (group, inverse),
                _ => {
                    let Some(entry) = renderer.texture(texture) else {
                        continue;
                    };
                    #[allow(
                        clippy::cast_precision_loss,
                        reason = "texture sides sit far below 2^24"
                    )]
                    let inverse = [
                        1.0 / entry.extent.width as f32,
                        1.0 / entry.extent.height as f32,
                    ];
                    cached = Some((texture, &entry.group, inverse));
                    (&entry.group, inverse)
                }
            };
            let mut record = self.records[i];
            record[8] *= inverse[0];
            record[9] *= inverse[1];
            record[10] *= inverse[0];
            record[11] *= inverse[1];
            record[20] *= inverse[0];
            record[21] *= inverse[1];
            self.stream.push_f32(&record);
            match self.batches.last_mut() {
                Some(batch) if batch.texture == texture && batch.flags == flags => {
                    batch.count += 1;
                }
                _ => self.batches.push(Batch {
                    texture,
                    group: group.clone(),
                    flags,
                    first: drawn,
                    count: 1,
                }),
            }
            drawn += 1;
        }
        self.stream.prepare(device)?;

        self.draws.clear();
        self.normal_draws.clear();
        let light_group = lighting.map_or(&renderer.unlit_group, Lighting2d::light_group);
        let mut normal_batches = 0;
        for batch in &self.batches {
            let blend = BlendMode::ALL[usize::from(batch.flags & 7).min(4)];
            let lit = batch.flags & 8 != 0;
            let view = self.views[usize::from(batch.flags >> 8)];
            let push = self.push_bytes(&view);
            let mut draw = Draw::new(&renderer.sprite_pipelines[blend.index()])
                .bind(0, &batch.group)
                .bind(1, light_group)
                .vertex_stream(0, self.stream.buffer(), 0)
                .vertices(0, 6)
                .instances(batch.first, batch.count);
            if self.sub_viewport {
                draw = draw
                    .viewport(Viewport::new(
                        self.origin.x,
                        self.origin.y,
                        self.viewport.x,
                        self.viewport.y,
                    ))
                    .scissor(self.scissor());
            }
            self.draws.push_with(draw, &push);
            if lit {
                let normal = Draw::new(&renderer.sprite_normal)
                    .bind(0, &batch.group)
                    .vertex_stream(0, self.stream.buffer(), 0)
                    .vertices(0, 6)
                    .instances(batch.first, batch.count);
                self.normal_draws.push_with(normal, &push);
                normal_batches += 1;
            }
        }
        // Preparing again (for example after removing a texture) must
        // not count the same stale sprite a second time.
        self.stats.skipped = self.stats.pushed - self.stats.culled - drawn;
        self.stats.drawn = drawn;
        self.stats.batches = u32::try_from(self.batches.len()).unwrap_or(u32::MAX);
        self.stats.normal_batches = normal_batches;
        Ok(())
    }

    fn scissor(&self) -> ScissorRect {
        scissor_of(Rect::from_min_size(self.origin, self.viewport))
    }

    fn push_bytes(&self, view: &ViewState) -> [u8; VIEW_PUSH_BYTES as usize] {
        let [a, b, c, d, tx, ty] = view.clip;
        f32_bytes([
            a,
            c,
            tx,
            if self.snap { 1.0 } else { 0.0 },
            b,
            d,
            ty,
            0.0,
            self.origin.x,
            self.origin.y,
            self.viewport.x,
            self.viewport.y,
            0.0,
            0.0,
            0.0,
            0.0,
        ])
    }

    /// The colour draws, sorted and batched, for a pass whose colour
    /// format is the renderer's.
    #[must_use]
    pub fn draws(&self) -> &DrawList {
        &self.draws
    }

    /// The lit sprites' draws for the lighting's normal pass.
    #[must_use]
    pub fn normal_draws(&self) -> &DrawList {
        &self.normal_draws
    }

    /// The instance bytes, for `Frame::writes`.
    #[must_use]
    pub fn write(&self) -> BufferWrite<'_> {
        self.stream.write()
    }

    /// Counts for the frame.
    #[must_use]
    pub fn stats(&self) -> SceneStats {
        self.stats
    }

    /// The view size in target pixels, as given to `begin`.
    #[must_use]
    pub fn viewport(&self) -> Vec2 {
        self.viewport
    }
}

impl core::fmt::Debug for SpriteScene {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SpriteScene")
            .field("viewport", &self.viewport)
            .field("sprites", &self.records.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_flags_separate_blend_lit_and_view() {
        let id = TextureId::from_raw_for_tests(0);
        let base = SpriteDraw::new(id);
        let all = [
            flags(&base),
            flags(&base.blend(BlendMode::Additive)),
            flags(&base.lit(true)),
            flags(&base.view(ViewId(3))),
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(flags(&base.view(ViewId(3))) >> 8, 3);
        assert_eq!(flags(&base.blend(BlendMode::Subtract)) & 7, 4);
    }

    #[test]
    fn layer_sorts_default_to_order() {
        assert_eq!(LayerSort::default(), LayerSort::Order);
        assert_eq!(LayerSort::Y, LayerSort::Axis(Vec2::new(0.0, 1.0)));
    }
}
