//! The general frame: passes over any number of images, drawn by owned
//! [`Draw`] records.
//!
//! A [`Frame`] is this frame's buffer bytes plus a list of
//! [`FramePass`]es. Each pass names its colour targets (the surface or
//! [`Image`]s, optionally resolving multisampled ones), an optional depth
//! target, and a [`DrawList`]. Image layouts are tracked and moved by the
//! recorder: an image rendered by one pass can be sampled by any later
//! pass, as often as the frame likes.
//!
//! Nothing here has a fixed ceiling: the per-frame bookkeeping lives in
//! vectors owned by the target and reused, so a steady-state frame
//! allocates nothing however many images, draws or resources it names.

use std::rc::Rc;

use ash::vk;

use crate::config::{Color, Extent};
use crate::error::TargetError;
use crate::vk::bind::{BindGroup, BindGroupInner, MAX_BIND_GROUPS, MAX_DYNAMIC_OFFSETS};
use crate::vk::buffer::{Buffer, BufferInner, BufferUsage, MAX_FRAME_SLOTS, TargetLife};
use crate::vk::device::{Device, DeviceShared};
use crate::vk::format::Format;
use crate::vk::gpipeline::{GraphicsPipeline, GraphicsPipelineInner, MAX_VERTEX_STREAMS};
use crate::vk::image::{Image, ImageInner, SubRange, layout_masks};
use crate::vk::image_io::{ImageRegion, overlaps_earlier, write_after_write};
use crate::vk::mesh::{Mesh, MeshInner};
use crate::vk::pass::{ClearValue, LoadOp, StoreOp};
use crate::vk::static_buffer::StaticBuffer;

/// The most colour targets a pass can carry on any adapter; the adapter's
/// own ceiling is [`Limits::max_color_targets`](crate::Limits::max_color_targets).
pub const MAX_COLOR_TARGETS: usize = 8;

/// How many draw lists one pass may carry.
pub const MAX_PASS_DRAW_LISTS: usize = 8;

/// The region of a target a draw covers, in pixels, and the depth range
/// it maps to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// The depth clip-space zero maps to.
    pub min_depth: f32,
    /// The depth clip-space one maps to.
    pub max_depth: f32,
}

impl Viewport {
    /// A viewport over a pixel rectangle with the full depth range.
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
            min_depth: 0.0,
            max_depth: 1.0,
        }
    }
}

/// The pixel rectangle outside which a draw's fragments are discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScissorRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl ScissorRect {
    /// A scissor rectangle.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The width of the indices in an index stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexFormat {
    /// 16-bit indices.
    U16,
    /// 32-bit indices.
    U32,
}

impl IndexFormat {
    const fn to_vk(self) -> vk::IndexType {
        match self {
            Self::U16 => vk::IndexType::UINT16,
            Self::U32 => vk::IndexType::UINT32,
        }
    }

    const fn bytes(self) -> u64 {
        match self {
            Self::U16 => 2,
            Self::U32 => 4,
        }
    }
}

/// One draw: a pipeline, what it binds, the geometry it walks and its
/// per-draw state.
///
/// A draw owns shared handles to everything it names, so it has no
/// lifetime: keep draws in a [`DrawList`] and reuse the list every frame.
#[derive(Clone)]
pub struct Draw {
    pipeline: Rc<GraphicsPipelineInner>,
    groups: [Option<Rc<BindGroupInner>>; MAX_BIND_GROUPS],
    dynamic_offsets: [u32; MAX_DYNAMIC_OFFSETS],
    dynamic_counts: [u8; MAX_BIND_GROUPS],
    mesh: Option<Rc<MeshInner>>,
    streams: [Option<(Rc<BufferInner>, u32)>; MAX_VERTEX_STREAMS],
    index_stream: Option<(Rc<BufferInner>, u32, IndexFormat)>,
    index_range: Option<(u32, u32)>,
    vertex_range: Option<(u32, u32)>,
    base_vertex: i32,
    first_instance: u32,
    instance_count: u32,
    viewport: Option<Viewport>,
    scissor: Option<ScissorRect>,
    stencil_reference: u32,
    /// Set by a builder call that could not be honoured; the frame check
    /// refuses the draw with this message.
    fault: Option<&'static str>,
    push_offset: u32,
    push_len: u32,
}

impl Draw {
    /// A draw through `pipeline`: one instance, the whole target, no
    /// geometry or bindings yet.
    #[must_use]
    pub fn new(pipeline: &GraphicsPipeline) -> Self {
        Self {
            pipeline: Rc::clone(&pipeline.inner),
            groups: [const { None }; MAX_BIND_GROUPS],
            dynamic_offsets: [0; MAX_DYNAMIC_OFFSETS],
            dynamic_counts: [0; MAX_BIND_GROUPS],
            mesh: None,
            streams: [const { None }; MAX_VERTEX_STREAMS],
            index_stream: None,
            index_range: None,
            vertex_range: None,
            base_vertex: 0,
            first_instance: 0,
            instance_count: 1,
            viewport: None,
            scissor: None,
            stencil_reference: 0,
            fault: None,
            push_offset: 0,
            push_len: 0,
        }
    }

    /// Bind `group` as descriptor set `set`, below
    /// [`MAX_BIND_GROUPS`](crate::MAX_BIND_GROUPS). Binding a set again
    /// replaces what was bound there.
    #[must_use]
    pub fn bind(self, set: u32, group: &BindGroup) -> Self {
        self.bind_dynamic(set, group, &[])
    }

    /// Bind `group` as descriptor set `set`, with one byte offset per
    /// [`UniformBlockDynamic`](crate::BindKind::UniformBlockDynamic)
    /// entry of its layout, in binding-number order. Each offset is a
    /// multiple of
    /// [`Limits::uniform_offset_alignment`](crate::Limits::uniform_offset_alignment)
    /// and is added to the entry's own offset.
    ///
    /// Binding a set again replaces its group and its offsets, in any
    /// order of sets — one template draw can be cloned and re-bound per
    /// object. A set index out of range, or more than
    /// [`MAX_DYNAMIC_OFFSETS`](crate::MAX_DYNAMIC_OFFSETS) offsets on one
    /// draw, makes the draw invalid: the frame that carries it is
    /// refused by name instead of drawn.
    #[must_use]
    pub fn bind_dynamic(mut self, set: u32, group: &BindGroup, offsets: &[u32]) -> Self {
        let set = set as usize;
        if set >= MAX_BIND_GROUPS {
            self.fault = Some("a draw binds sets 0..MAX_BIND_GROUPS");
            return self;
        }
        let count = |counts: &[u8]| counts.iter().map(|&n| n as usize).sum::<usize>();
        let before = count(&self.dynamic_counts[..set]);
        let old = self.dynamic_counts[set] as usize;
        let after = count(&self.dynamic_counts[set + 1..]);
        if before + offsets.len() + after > MAX_DYNAMIC_OFFSETS {
            self.fault = Some("a draw carries at most MAX_DYNAMIC_OFFSETS per-draw offsets");
            return self;
        }
        // The offsets of later sets move to follow this set's new ones.
        self.dynamic_offsets
            .copy_within(before + old..before + old + after, before + offsets.len());
        self.dynamic_offsets[before..before + offsets.len()].copy_from_slice(offsets);
        self.dynamic_counts[set] = u8::try_from(offsets.len()).unwrap_or(u8::MAX);
        self.groups[set] = Some(Rc::clone(&group.inner));
        self
    }

    /// Draw `mesh`: its vertices feed vertex slot 0 and its indices walk
    /// them. The whole mesh is drawn unless [`indices`](Self::indices)
    /// narrows it.
    #[must_use]
    pub fn mesh(mut self, mesh: &Mesh) -> Self {
        self.mesh = Some(Rc::clone(&mesh.inner));
        self
    }

    /// Feed vertex slot `slot` from a per-frame buffer, starting
    /// `byte_offset` bytes into this frame's contents: per-instance
    /// records beside a mesh, or immediate geometry on its own. A slot
    /// not below [`MAX_VERTEX_STREAMS`](crate::MAX_VERTEX_STREAMS) makes
    /// the draw invalid: its frame is refused by name.
    #[must_use]
    pub fn vertex_stream(mut self, slot: u32, buffer: &Buffer, byte_offset: u32) -> Self {
        match self.streams.get_mut(slot as usize) {
            Some(stream) => *stream = Some((Rc::clone(&buffer.inner), byte_offset)),
            None => self.fault = Some("a draw feeds vertex slots 0..MAX_VERTEX_STREAMS"),
        }
        self
    }

    /// Feed vertex slot `slot` from a [`StaticBuffer`], starting
    /// `byte_offset` bytes in: an extra vertex stream of a static mesh
    /// (skin weights, a second coordinate set), or static per-instance
    /// records. A slot not below
    /// [`MAX_VERTEX_STREAMS`](crate::MAX_VERTEX_STREAMS) makes the draw
    /// invalid: its frame is refused by name.
    #[must_use]
    pub fn vertex_buffer(mut self, slot: u32, buffer: &StaticBuffer, byte_offset: u32) -> Self {
        match self.streams.get_mut(slot as usize) {
            Some(stream) => *stream = Some((Rc::clone(&buffer.inner), byte_offset)),
            None => self.fault = Some("a draw feeds vertex slots 0..MAX_VERTEX_STREAMS"),
        }
        self
    }

    /// Take indices from a [`StaticBuffer`], starting `byte_offset` bytes
    /// in (a multiple of the index width). The range comes from
    /// [`indices`](Self::indices).
    #[must_use]
    pub fn index_buffer(
        mut self,
        buffer: &StaticBuffer,
        byte_offset: u32,
        format: IndexFormat,
    ) -> Self {
        self.index_stream = Some((Rc::clone(&buffer.inner), byte_offset, format));
        self
    }

    /// Take indices from a per-frame buffer, starting `byte_offset` bytes
    /// into this frame's contents (a multiple of the index width). The
    /// range comes from [`indices`](Self::indices).
    #[must_use]
    pub fn index_stream(mut self, buffer: &Buffer, byte_offset: u32, format: IndexFormat) -> Self {
        self.index_stream = Some((Rc::clone(&buffer.inner), byte_offset, format));
        self
    }

    /// Draw `count` indices starting at index `first`.
    #[must_use]
    pub const fn indices(mut self, first: u32, count: u32) -> Self {
        self.index_range = Some((first, count));
        self
    }

    /// Add `base` to every index before it addresses a vertex.
    #[must_use]
    pub const fn base_vertex(mut self, base: i32) -> Self {
        self.base_vertex = base;
        self
    }

    /// Draw `count` vertices starting at vertex `first`, without indices
    /// — immediate geometry, or a stage that derives its vertices from
    /// `gl_VertexIndex`.
    #[must_use]
    pub const fn vertices(mut self, first: u32, count: u32) -> Self {
        self.vertex_range = Some((first, count));
        self
    }

    /// Draw `count` instances; `first` is the value `gl_InstanceIndex`
    /// starts at, and the record per-instance vertex slots start at.
    #[must_use]
    pub const fn instances(mut self, first: u32, count: u32) -> Self {
        self.first_instance = first;
        self.instance_count = count;
        self
    }

    /// Restrict the draw to a viewport (default: the whole target).
    #[must_use]
    pub const fn viewport(mut self, viewport: Viewport) -> Self {
        self.viewport = Some(viewport);
        self
    }

    /// Discard fragments outside a rectangle (default: the whole target).
    #[must_use]
    pub const fn scissor(mut self, scissor: ScissorRect) -> Self {
        self.scissor = Some(scissor);
        self
    }

    /// The reference value of the stencil test and of
    /// [`StencilOp::Replace`](crate::StencilOp::Replace).
    #[must_use]
    pub const fn stencil_reference(mut self, reference: u32) -> Self {
        self.stencil_reference = reference;
        self
    }
}

impl core::fmt::Debug for Draw {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Draw")
            .field("mesh", &self.mesh.is_some())
            .field("index_range", &self.index_range)
            .field("vertex_range", &self.vertex_range)
            .field("instances", &(self.first_instance, self.instance_count))
            .finish_non_exhaustive()
    }
}

/// Reusable storage for a pass's draws and the push-constant bytes they
/// carry. [`clear`](Self::clear) keeps the capacity, so a list refilled
/// every frame stops allocating once it has reached its working size.
#[derive(Default, Debug)]
pub struct DrawList {
    draws: Vec<Draw>,
    push: Vec<u8>,
}

impl DrawList {
    /// An empty list.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget every draw, keeping the storage.
    pub fn clear(&mut self) {
        self.draws.clear();
        self.push.clear();
    }

    /// The number of draws.
    #[must_use]
    pub fn len(&self) -> usize {
        self.draws.len()
    }

    /// Whether the list holds no draws.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    /// Each draw with its push-constant bytes, in push order — for
    /// forwarding one system's draws into another's list or phase.
    pub fn iter(&self) -> impl Iterator<Item = (&Draw, &[u8])> + '_ {
        self.draws.iter().map(|draw| {
            let start = draw.push_offset as usize;
            let bytes = self
                .push
                .get(start..start + draw.push_len as usize)
                .unwrap_or(&[]);
            (draw, bytes)
        })
    }

    /// Append every draw of `other`, push constants included, after the
    /// draws already here.
    pub fn extend_from(&mut self, other: &DrawList) {
        let base = u32::try_from(self.push.len()).unwrap_or(u32::MAX);
        self.push.extend_from_slice(&other.push);
        self.draws.extend(other.draws.iter().map(|draw| {
            let mut draw = draw.clone();
            draw.push_offset = draw.push_offset.saturating_add(base);
            draw
        }));
    }

    /// Append a draw whose pipeline declares no push constants.
    pub fn push(&mut self, draw: Draw) {
        self.push_with(draw, &[]);
    }

    /// Append a draw with its push-constant bytes: exactly as many as its
    /// pipeline declares.
    pub fn push_with(&mut self, mut draw: Draw, push_constants: &[u8]) {
        draw.push_offset = u32::try_from(self.push.len()).unwrap_or(u32::MAX);
        draw.push_len = u32::try_from(push_constants.len()).unwrap_or(u32::MAX);
        self.push.extend_from_slice(push_constants);
        self.draws.push(draw);
    }
}

/// This frame's bytes for one region of a per-frame buffer.
///
/// A per-frame buffer keeps one region per frame in flight, so its
/// contents do not carry over: whatever a frame reads from a buffer, that
/// frame writes.
#[derive(Clone, Copy)]
pub struct BufferWrite<'a> {
    buffer: Option<&'a Buffer>,
    offset: usize,
    bytes: &'a [u8],
}

impl<'a> BufferWrite<'a> {
    /// A write of nothing, for filling a fixed-size array of writes
    /// before the real ones are put in.
    pub const EMPTY: BufferWrite<'static> = BufferWrite {
        buffer: None,
        offset: 0,
        bytes: &[],
    };

    /// Write `bytes` at `offset` into this frame's region of `buffer`.
    /// `offset + bytes.len()` must not exceed the buffer's capacity.
    #[must_use]
    pub fn new(buffer: &'a Buffer, offset: usize, bytes: &'a [u8]) -> Self {
        Self {
            buffer: Some(buffer),
            offset,
            bytes,
        }
    }
}

impl core::fmt::Debug for BufferWrite<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BufferWrite")
            .field("offset", &self.offset)
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// Plain numeric slices viewed as the bytes a GPU buffer wants, in the
/// host's byte order.
pub mod bytes {
    /// The bytes of a slice of `f32`.
    #[must_use]
    pub fn of_f32(values: &[f32]) -> &[u8] {
        // SAFETY: `f32` has no padding and every byte of it is
        // initialised; `u8` has alignment one; the length is the slice's
        // exact size in bytes and the borrow carries the lifetime.
        unsafe { core::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
    }

    /// The bytes of a slice of `u32`.
    #[must_use]
    pub fn of_u32(values: &[u32]) -> &[u8] {
        // SAFETY: as `of_f32`, for `u32`.
        unsafe { core::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
    }

    /// The bytes of a slice of `u16`.
    #[must_use]
    pub fn of_u16(values: &[u16]) -> &[u8] {
        // SAFETY: as `of_f32`, for `u16`.
        unsafe { core::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
    }
}

/// A CPU-side byte arena and the per-frame buffer it is flushed into:
/// immediate geometry (lines, UI, particles, ribbons), instance records,
/// per-object blocks.
///
/// Each frame: [`clear`](Self::clear), push bytes and remember the
/// offsets, [`prepare`](Self::prepare), build draws that name
/// [`buffer`](Self::buffer) at those offsets, and put
/// [`write`](Self::write) in [`Frame::writes`]. Once the arena and the
/// buffer have grown to the working size, none of this allocates.
pub struct Stream {
    bytes: Vec<u8>,
    buffer: Buffer,
}

impl Device {
    /// Create a stream whose buffer starts at `capacity` bytes (at least
    /// one); it grows when a frame needs more.
    ///
    /// # Errors
    ///
    /// As [`Device::create_buffer`].
    pub fn create_stream(&self, capacity: usize) -> Result<Stream, TargetError> {
        let capacity = capacity.max(1);
        // The GPU buffer first: it refuses a capacity no heap can hold,
        // before any host memory is reserved for it.
        let buffer = self.create_buffer(capacity, BufferUsage::PerFrame)?;
        let mut bytes = Vec::new();
        // A reservation the host cannot make only means the arena grows
        // as bytes are pushed; it is a head start, not a requirement.
        let _ = bytes.try_reserve_exact(capacity);
        Ok(Stream { bytes, buffer })
    }
}

impl Stream {
    /// Forget this frame's bytes, keeping the storage.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// The number of bytes pushed since the last clear.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing has been pushed since the last clear.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Append bytes; returns the byte offset they landed at.
    pub fn push(&mut self, bytes: &[u8]) -> u32 {
        let offset = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        self.bytes.extend_from_slice(bytes);
        offset
    }

    /// Pad with zeros to a multiple of `align` bytes, then append;
    /// returns the byte offset the bytes landed at.
    pub fn push_aligned(&mut self, bytes: &[u8], align: u32) -> u32 {
        let align = align.max(1) as usize;
        let padded = self.bytes.len().div_ceil(align) * align;
        self.bytes.resize(padded, 0);
        self.push(bytes)
    }

    /// Append `f32` values; returns the byte offset they landed at.
    pub fn push_f32(&mut self, values: &[f32]) -> u32 {
        self.push(bytes::of_f32(values))
    }

    /// Append `u32` values; returns the byte offset they landed at.
    pub fn push_u32(&mut self, values: &[u32]) -> u32 {
        self.push(bytes::of_u32(values))
    }

    /// Append `u16` values; returns the byte offset they landed at.
    pub fn push_u16(&mut self, values: &[u16]) -> u32 {
        self.push(bytes::of_u16(values))
    }

    /// Make the buffer large enough for what was pushed, replacing it
    /// with a larger one if needed. Call after filling and before
    /// building anything that names [`buffer`](Self::buffer): growth
    /// changes the buffer's identity, so bind groups over the old one
    /// must be rebuilt (the return value says whether that happened).
    ///
    /// # Errors
    ///
    /// As [`Device::create_buffer`].
    pub fn prepare(&mut self, device: &Device) -> Result<bool, TargetError> {
        if self.bytes.len() <= self.buffer.capacity() {
            return Ok(false);
        }
        let capacity = self
            .bytes
            .len()
            .checked_next_power_of_two()
            .unwrap_or(self.bytes.len());
        let replaced = std::mem::replace(
            &mut self.buffer,
            device.create_buffer(capacity, BufferUsage::PerFrame)?,
        );
        // Anything still naming the old buffer would read bytes no write
        // reaches again: the frame check refuses it by name.
        replaced.inner.retired.set(true);
        Ok(true)
    }

    /// The per-frame buffer draws and bind groups name.
    #[must_use]
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// This frame's bytes as a write for [`Frame::writes`].
    #[must_use]
    pub fn write(&self) -> BufferWrite<'_> {
        BufferWrite::new(&self.buffer, 0, &self.bytes)
    }
}

impl core::fmt::Debug for Stream {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Stream")
            .field("len", &self.bytes.len())
            .field("capacity", &self.buffer.capacity())
            .finish()
    }
}

/// What a pass renders into at one attachment point.
#[derive(Clone, Debug)]
pub enum Target {
    /// The target's own surface: the window, or the offscreen target's
    /// image.
    Surface,
    /// One mip level of one layer of a render-target [`Image`].
    Image {
        /// The image.
        image: Image,
        /// The mip level.
        mip: u32,
        /// The layer (cube face, array layer).
        layer: u32,
    },
}

impl Target {
    /// Mip 0, layer 0 of `image`.
    #[must_use]
    pub fn image(image: &Image) -> Self {
        Self::subresource(image, 0, 0)
    }

    /// One mip level of one layer of `image`.
    #[must_use]
    pub fn subresource(image: &Image, mip: u32, layer: u32) -> Self {
        Self::Image {
            image: image.clone(),
            mip,
            layer,
        }
    }
}

/// One colour target of a pass.
#[derive(Clone, Debug)]
pub struct ColorTarget {
    /// Where the pass renders.
    pub target: Target,
    /// What the target holds when the pass begins.
    pub load: LoadOp,
    /// Whether the result is kept.
    pub store: StoreOp,
    /// Where a multisampled target is resolved at the end of the pass.
    pub resolve: Option<Target>,
}

impl ColorTarget {
    /// Clear to `color`, render, keep.
    #[must_use]
    pub fn clear(target: Target, color: Color) -> Self {
        Self::new(
            target,
            LoadOp::Clear(ClearValue::Color(color)),
            StoreOp::Store,
        )
    }

    /// Render over what the target already holds, keep.
    #[must_use]
    pub fn load(target: Target) -> Self {
        Self::new(target, LoadOp::Load, StoreOp::Store)
    }

    /// A colour target with explicit load and store operations.
    #[must_use]
    pub fn new(target: Target, load: LoadOp, store: StoreOp) -> Self {
        Self {
            target,
            load,
            store,
            resolve: None,
        }
    }

    /// Resolve this multisampled target into `target` (single-sampled,
    /// same format and size) when the pass ends.
    #[must_use]
    pub fn resolve_to(mut self, target: Target) -> Self {
        self.resolve = Some(target);
        self
    }
}

/// The depth (and stencil) target of a pass.
#[derive(Clone, Debug)]
pub struct DepthTarget {
    /// The depth image.
    pub image: Image,
    /// The mip level rendered.
    pub mip: u32,
    /// The layer rendered (shadow cascade, cube face).
    pub layer: u32,
    /// What the target holds when the pass begins.
    pub load: LoadOp,
    /// Whether the result is kept.
    pub store: StoreOp,
    /// Test against the depth without writing it, which lets the same
    /// pass also sample the image.
    pub read_only: bool,
    /// Where a multisampled depth target is resolved (sample zero) when
    /// the pass ends.
    pub resolve: Option<Image>,
}

impl DepthTarget {
    /// Clear depth to `depth` (and stencil to zero), render, keep. Under
    /// reversed Z the far plane is `0.0`.
    #[must_use]
    pub fn clear(image: &Image, depth: f32) -> Self {
        Self {
            image: image.clone(),
            mip: 0,
            layer: 0,
            load: LoadOp::Clear(ClearValue::Depth(depth)),
            store: StoreOp::Store,
            read_only: false,
            resolve: None,
        }
    }

    /// Render over the depth the image already holds, keep.
    #[must_use]
    pub fn load(image: &Image) -> Self {
        Self {
            load: LoadOp::Load,
            ..Self::clear(image, 0.0)
        }
    }

    /// Test against the depth the image already holds without writing
    /// it; the pass may sample the same image. Pipelines drawing in such
    /// a pass must not write depth.
    #[must_use]
    pub fn read_only(image: &Image) -> Self {
        Self {
            read_only: true,
            ..Self::load(image)
        }
    }

    /// Render one mip level of one layer instead of mip 0, layer 0.
    #[must_use]
    pub fn subresource(mut self, mip: u32, layer: u32) -> Self {
        self.mip = mip;
        self.layer = layer;
        self
    }

    /// Set whether the result is kept.
    #[must_use]
    pub fn store(mut self, op: StoreOp) -> Self {
        self.store = op;
        self
    }

    /// Resolve this multisampled depth into `image` (single-sampled, same
    /// format and size) when the pass ends.
    #[must_use]
    pub fn resolve_to(mut self, image: &Image) -> Self {
        self.resolve = Some(image.clone());
        self
    }
}

/// One pass of a [`Frame`]: where it renders and what it draws.
#[derive(Clone, Debug)]
pub struct FramePass<'a> {
    color: [Option<ColorTarget>; MAX_COLOR_TARGETS],
    color_count: usize,
    depth: Option<DepthTarget>,
    lists: [(&'a [Draw], &'a [u8]); MAX_PASS_DRAW_LISTS],
    list_count: usize,
    /// Set by a builder call that could not be honoured; the frame check
    /// refuses the pass with this message.
    fault: Option<&'static str>,
}

impl<'a> FramePass<'a> {
    /// A pass over the given colour targets, location `i` at index `i`:
    /// none for a depth-only pass, at most
    /// [`Limits::max_color_targets`](crate::Limits::max_color_targets).
    /// Every target of a pass has the same size and sample count. More
    /// than [`MAX_COLOR_TARGETS`] targets make the pass invalid: its
    /// frame is refused by name.
    #[must_use]
    pub fn new(color: &[ColorTarget]) -> Self {
        let mut targets = [const { None }; MAX_COLOR_TARGETS];
        for (slot, target) in targets.iter_mut().zip(color) {
            *slot = Some(target.clone());
        }
        Self {
            color: targets,
            color_count: color.len().min(MAX_COLOR_TARGETS),
            depth: None,
            lists: [(&[], &[]); MAX_PASS_DRAW_LISTS],
            list_count: 0,
            fault: (color.len() > MAX_COLOR_TARGETS)
                .then_some("a pass carries at most MAX_COLOR_TARGETS colour targets"),
        }
    }

    /// Attach a depth target.
    #[must_use]
    pub fn depth(mut self, depth: DepthTarget) -> Self {
        self.depth = Some(depth);
        self
    }

    /// Add a list of draws, issued in list order after the draws of any
    /// list added before it. Several lists let separate systems — a
    /// scene, its effects, an overlay — each keep their own and still
    /// share a pass. More than [`MAX_PASS_DRAW_LISTS`] lists make the
    /// pass invalid: its frame is refused by name.
    #[must_use]
    pub fn draws(mut self, list: &'a DrawList) -> Self {
        if let Some(slot) = self.lists.get_mut(self.list_count) {
            *slot = (&list.draws, &list.push);
            self.list_count += 1;
        } else {
            self.fault = Some("a pass carries at most MAX_PASS_DRAW_LISTS draw lists");
        }
        self
    }

    /// Every draw of the pass in issue order, with the push-constant
    /// bytes of the list it came from.
    fn draw_iter(&self) -> impl Iterator<Item = (&'a Draw, &'a [u8])> + '_ {
        self.lists[..self.list_count]
            .iter()
            .flat_map(|&(draws, push)| draws.iter().map(move |draw| (draw, push)))
    }
}

/// One frame of the general path.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    /// This frame's bytes for every per-frame buffer it reads.
    pub writes: &'a [BufferWrite<'a>],
    /// The passes, recorded in order.
    pub passes: &'a [FramePass<'a>],
}

/// The surface a frame's `Target::Surface` resolves to.
pub(crate) struct SurfaceInfo {
    pub(crate) image: vk::Image,
    pub(crate) view: vk::ImageView,
    pub(crate) extent: Extent,
    pub(crate) format: Format,
    /// The layout the recorder leaves the surface in.
    pub(crate) final_layout: vk::ImageLayout,
}

/// Which frame is being recorded, and into which slot.
#[derive(Clone, Copy)]
pub(crate) struct FrameSlot<'t> {
    /// The frame slot whose buffer regions this frame owns.
    pub(crate) slot: usize,
    /// The liveness of the target recording the frame.
    pub(crate) owner: &'t TargetLife,
    /// This frame's identity, from the device's serial counter.
    pub(crate) stamp: u64,
}

/// A resource a recorded frame references.
enum Held {
    Pipeline(#[allow(dead_code)] Rc<GraphicsPipelineInner>),
    Group(#[allow(dead_code)] Rc<BindGroupInner>),
    Mesh(#[allow(dead_code)] Rc<MeshInner>),
    Buffer(#[allow(dead_code)] Rc<BufferInner>),
    Image(#[allow(dead_code)] Rc<ImageInner>),
}

/// Above this size a frame's upload staging buffer is replaced by a
/// smaller one once a frame needs less than a quarter of it.
const STAGING_SHRINK_ABOVE: usize = 8 * 1024 * 1024;

/// A host-visible buffer the frame's queued uploads are copied
/// from. Owned by a frame slot's state and reused while it is large
/// enough.
struct FrameStaging {
    shared: Rc<DeviceShared>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    capacity: usize,
}

impl FrameStaging {
    fn fit(
        slot: &mut Option<Self>,
        shared: &Rc<DeviceShared>,
        needed: usize,
    ) -> Result<(), TargetError> {
        // Replaced when too small, and when an outlier left it more than
        // four times what a frame now needs. The old buffer may die: this
        // slot's previous frame has ended.
        let refit = slot.as_ref().is_none_or(|staging| {
            staging.capacity < needed
                || (staging.capacity > STAGING_SHRINK_ABOVE && staging.capacity / 4 > needed)
        });
        if refit {
            *slot = None;
            let capacity = needed
                .max(64 * 1024)
                .checked_next_power_of_two()
                .unwrap_or(needed);
            *slot = Some(Self::create(shared, capacity)?);
        }
        Ok(())
    }

    fn create(shared: &Rc<DeviceShared>, capacity: usize) -> Result<Self, TargetError> {
        use crate::vk::offscreen::{creation, pick_memory_type};
        let device = &shared.device;
        let info = vk::BufferCreateInfo::default()
            .size(capacity as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the buffer.
        let buffer = unsafe { device.create_buffer(&info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateBuffer(frame staging)", code))?;
        // From here `staging` owns what exists: dropping it on an early
        // return destroys the buffer and frees the memory (a null memory
        // handle is legal to free).
        let mut staging = Self {
            shared: Rc::clone(shared),
            buffer,
            memory: vk::DeviceMemory::null(),
            mapped: core::ptr::null_mut(),
            capacity,
        };
        // SAFETY: buffer live; instance and physical device live.
        let (requirements, memory_properties) = unsafe {
            (
                device.get_buffer_memory_requirements(buffer),
                shared
                    .instance
                    .get_physical_device_memory_properties(shared.physical),
            )
        };
        let memory_type = pick_memory_type(
            &memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or(TargetError::Creation {
            call: "frame staging memory type",
            code: 0,
        })?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: device live; info local.
        staging.memory = unsafe { device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkAllocateMemory(frame staging)", code))?;
        // SAFETY: buffer and memory live; offset 0 within an allocation
        // sized from this buffer's requirements; the memory is
        // HOST_VISIBLE and not mapped; WHOLE_SIZE maps all of it.
        staging.mapped = unsafe {
            device
                .bind_buffer_memory(buffer, staging.memory, 0)
                .and_then(|()| {
                    device.map_memory(
                        staging.memory,
                        0,
                        vk::WHOLE_SIZE,
                        vk::MemoryMapFlags::empty(),
                    )
                })
        }
        .map_err(|code| creation("vkMapMemory(frame staging)", code))?
        .cast::<u8>();
        Ok(staging)
    }
}

impl Drop for FrameStaging {
    fn drop(&mut self) {
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // both handles were created with these callbacks (a null memory
        // handle is legal to free). No submit reads the buffer: it is
        // replaced or dropped only once its slot's previous frame has
        // provably ended, or at the target's teardown after its quiesce.
        // Freeing the memory releases the mapping.
        unsafe {
            self.shared
                .device
                .destroy_buffer(self.buffer, Some(&self.shared.alloc_cbs()));
            self.shared
                .device
                .free_memory(self.memory, Some(&self.shared.alloc_cbs()));
        }
    }
}

/// The bookkeeping of one frame slot, reused frame after frame.
#[derive(Default)]
pub(crate) struct FrameState {
    /// Everything the slot's recorded frame references, held until that
    /// frame's work has provably ended.
    held: Vec<Held>,
    /// The barriers of the pass being recorded.
    barriers: Vec<vk::ImageMemoryBarrier2<'static>>,
    /// Every tracked layout this frame changed — image, subresource
    /// index, what it was — so a frame that never reaches the queue can
    /// be undone.
    journal: Vec<(Rc<ImageInner>, u32, vk::ImageLayout)>,
    /// Where this slot's frame copies its queued image uploads from.
    staging: Option<FrameStaging>,
    /// Separate from images: static buffers need their initial contents
    /// on the very first draw, so a failed allocation must fail the frame.
    buffer_staging: Option<FrameStaging>,
    /// The queued uploads being recorded: the live images and their
    /// regions and copies.
    uploads: Vec<(Rc<ImageInner>, ImageRegion, vk::BufferImageCopy)>,
    /// Whether the frame being recorded carries the device's queued
    /// uploads, which leave the queue only when it is committed.
    carries_uploads: bool,
    image_staging_error: Option<TargetError>,
}

impl FrameState {
    /// A diagnostic sink may itself submit work or queue new uploads.
    /// Call it only after the target has committed or rolled back this
    /// frame and settled the slot, with no pending queues borrowed.
    pub(crate) fn report_upload_error(&mut self) {
        if let Some(error) = self.image_staging_error.take() {
            renew_diag::error!(
                target: "renew-rhi",
                "queued image uploads deferred again: {error}"
            );
        }
    }

    /// Drop the references of the slot's previous frame. Call only once
    /// that frame's work has provably ended.
    pub(crate) fn release(&mut self) {
        self.held.clear();
    }

    /// The frame reached the queue: its layout changes are now facts,
    /// and the uploads it carried leave the device's queue.
    pub(crate) fn commit(&mut self, shared: &DeviceShared) {
        self.journal.clear();
        let mut pending = shared.pending_buffers.borrow_mut();
        pending.bytes.clear();
        pending.writes.clear();
        if std::mem::take(&mut self.carries_uploads) {
            shared.pending_uploads.borrow_mut().clear();
        }
    }

    /// The frame never reached the queue: put every tracked layout back.
    /// Its uploads stay queued for the next frame. Also called before a
    /// frame is recorded, where a non-empty journal means the previous
    /// one unwound part-way.
    pub(crate) fn roll_back(&mut self) {
        for (image, index, layout) in self.journal.drain(..).rev() {
            image.set_layout_at(index as usize, layout);
        }
        self.carries_uploads = false;
    }
}

/// Retain `$inner` for the frame if this frame has not seen it yet.
macro_rules! hold {
    ($state:expr, $stamp:expr, $variant:ident, $inner:expr) => {
        if $inner.frame_stamp.get() != $stamp {
            $inner.frame_stamp.set($stamp);
            $state.held.push(Held::$variant(Rc::clone($inner)));
        }
    };
}

/// Claim a per-frame buffer for `owner` (a target's liveness) and retain
/// it. A buffer whose owner was dropped passes to `owner`.
fn hold_buffer(state: &mut FrameState, stamp: u64, owner: &TargetLife, buffer: &Rc<BufferInner>) {
    if buffer.frame_stamp.get() == stamp {
        return;
    }
    // A static buffer (no slot regions) has no owner: nothing writes it
    // from the host, so any target may read it.
    if buffer.slot_stride != 0 {
        let claimed = buffer.claim(owner);
        // The frame check refused a buffer another live target owns.
        debug_assert!(
            claimed,
            "a per-frame buffer belongs to one live target: its per-frame regions are owned \
             by whichever target last submitted against them"
        );
    }
    buffer.frame_stamp.set(stamp);
    state.held.push(Held::Buffer(Rc::clone(buffer)));
}

/// Copy the frame's buffer writes into slot `slot`'s regions and retain
/// the buffers.
///
/// # Panics
///
/// When a write reaches past its buffer's per-frame capacity — retained
/// in release builds, because the length bounds a copy into mapped
/// device memory.
pub(crate) fn write_buffers(
    shared: &Rc<DeviceShared>,
    frame: &Frame<'_>,
    at: FrameSlot<'_>,
    state: &mut FrameState,
) -> Result<(), TargetError> {
    let needed = shared.pending_buffers.borrow().bytes.len();
    if needed > 0 {
        FrameStaging::fit(&mut state.buffer_staging, shared, needed)?;
    }
    let FrameSlot { slot, owner, stamp } = at;
    assert!(slot < MAX_FRAME_SLOTS, "frame slot out of range");
    for write in frame.writes {
        let Some(buffer) = write.buffer else { continue };
        let inner = &buffer.inner;
        debug_assert!(
            Rc::ptr_eq(&inner.shared, shared),
            "buffer and target come from different devices"
        );
        hold_buffer(state, stamp, owner, inner);
        let end = write.offset.checked_add(write.bytes.len());
        assert!(
            end.is_some_and(|end| end <= inner.capacity),
            "a buffer write reaches past the buffer's per-frame capacity"
        );
        let region = usize::try_from(inner.slot_stride).unwrap_or(usize::MAX) * slot;
        // SAFETY: the mapping covers every slot region (`slot_stride *
        // MAX_FRAME_SLOTS` bytes, `slot_stride >= capacity`); the asserts
        // above bound the copy inside slot `slot`'s region; the target
        // proved that slot's previous frame ended before calling; the
        // memory is HOST_COHERENT, so no flush; source and destination
        // cannot overlap (caller slice vs device mapping).
        unsafe {
            core::ptr::copy_nonoverlapping(
                write.bytes.as_ptr(),
                inner.mapped.add(region + write.offset),
                write.bytes.len(),
            );
        }
    }
    Ok(())
}

/// Record static buffer updates before any draws. The slot is free and
/// [`write_buffers`] has reserved its staging space before image acquisition.
///
/// # Safety
///
/// As for [`record`]. The queue must be unchanged since [`write_buffers`].
unsafe fn record_buffer_uploads(
    shared: &DeviceShared,
    cmd: vk::CommandBuffer,
    stamp: u64,
    state: &mut FrameState,
) {
    let Some(staging) = &state.buffer_staging else {
        return;
    };
    let pending = shared.pending_buffers.borrow();
    if pending.bytes.is_empty() {
        return;
    }
    let device = &shared.device;
    let needed = pending.bytes.len();
    assert!(staging.capacity >= needed);
    // SAFETY: the previous submit using this slot ended. The mapping is
    // HOST_COHERENT, distinct from the host vector and large enough by
    // the check above. The live slot keeps staging through submission.
    unsafe {
        core::ptr::copy_nonoverlapping(pending.bytes.as_ptr(), staging.mapped, needed);
        for write in &pending.writes {
            if let Some(buffer) = write.buffer.upgrade() {
                hold!(state, stamp, Buffer, &buffer);
                // SAFETY: the slot now holds both buffers. Each range was
                // checked at enqueue. Order after earlier draws and copies,
                // including a partial overlap with another queued write.
                crate::vk::upload::cmd_order_buffer_write(device, cmd, true);
                device.cmd_copy_buffer(
                    cmd,
                    staging.buffer,
                    buffer.buffer,
                    &[vk::BufferCopy::default()
                        .src_offset(write.src as u64)
                        .dst_offset(write.dst as u64)
                        .size(write.len as u64)],
                );
            }
        }
        crate::vk::upload::cmd_order_buffer_write(device, cmd, false);
    }
}

/// What a [`Target`] resolves to for one pass.
struct Resolved<'f> {
    view: vk::ImageView,
    extent: Extent,
    format: Format,
    samples: u32,
    /// The image, mip level and layer; `None` for the surface.
    image: Option<(&'f Rc<ImageInner>, u32, u32)>,
}

/// Resolve `target`; `None` when it names an image that is not a render
/// target, or a mip level or layer the image does not have.
fn resolve_target(
    target: &Target,
    surface_view: vk::ImageView,
    surface_extent: Extent,
    surface_format: Format,
) -> Option<Resolved<'_>> {
    Some(match target {
        Target::Surface => Resolved {
            view: surface_view,
            extent: surface_extent,
            format: surface_format,
            samples: 1,
            image: None,
        },
        Target::Image { image, mip, layer } => Resolved {
            view: image.inner.attachment_view(*mip, *layer)?,
            extent: image.inner.mip_extent(*mip),
            format: image.inner.desc.format,
            samples: image.inner.desc.samples,
            image: Some((&image.inner, *mip, *layer)),
        },
    })
}

fn clear_color(load: LoadOp) -> vk::ClearValue {
    let color = match load {
        LoadOp::Clear(ClearValue::Color(color)) => color,
        _ => Color::new(0.0, 0.0, 0.0, 0.0),
    };
    vk::ClearValue {
        color: vk::ClearColorValue {
            float32: [color.r, color.g, color.b, color.a],
        },
    }
}

fn clear_depth(load: LoadOp) -> vk::ClearValue {
    let depth = match load {
        LoadOp::Clear(ClearValue::Depth(depth)) => depth,
        _ => 0.0,
    };
    vk::ClearValue {
        depth_stencil: vk::ClearDepthStencilValue { depth, stencil: 0 },
    }
}

/// The surface's layout while a frame is being recorded.
struct SurfaceTrack {
    layout: vk::ImageLayout,
}

impl SurfaceTrack {
    /// Attach the surface in `layout`: [`barrier_to`](Self::barrier_to),
    /// and a barrier with an unchanged layout when an earlier pass of the
    /// frame left it in that writable attachment layout (a scene pass,
    /// then an overlay pass loading it).
    fn attach(
        &mut self,
        surface: &SurfaceInfo,
        layout: vk::ImageLayout,
    ) -> Option<vk::ImageMemoryBarrier2<'static>> {
        if self.layout == layout && attachment_writes(layout) {
            let (stage, access) = layout_masks(layout);
            return Some(
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(stage)
                    .src_access_mask(access)
                    .dst_stage_mask(stage)
                    .dst_access_mask(access)
                    .old_layout(layout)
                    .new_layout(layout)
                    .image(surface.image)
                    .subresource_range(crate::vk::offscreen::color_range()),
            );
        }
        self.barrier_to(surface, layout)
    }

    fn barrier_to(
        &mut self,
        surface: &SurfaceInfo,
        new: vk::ImageLayout,
    ) -> Option<vk::ImageMemoryBarrier2<'static>> {
        if self.layout == new {
            return None;
        }
        // First use chains on the colour-output stage, which is where a
        // window target's submission waits for its acquired image.
        let (src_stage, src_access) = if self.layout == vk::ImageLayout::UNDEFINED {
            (
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::NONE,
            )
        } else {
            layout_masks(self.layout)
        };
        let (dst_stage, dst_access) = layout_masks(new);
        let barrier = vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst_access)
            .old_layout(self.layout)
            .new_layout(new)
            .image(surface.image)
            .subresource_range(crate::vk::offscreen::color_range());
        self.layout = new;
        Some(barrier)
    }
}

/// Whether a pass attaching an image in `layout` writes it, so that
/// attaching it again in the same layout still needs a barrier: a load
/// reads what the earlier pass wrote, blending reads it, and even a clear
/// is a write after a write.
fn attachment_writes(layout: vk::ImageLayout) -> bool {
    matches!(
        layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
            | vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
    )
}

/// Attach one subresource of a tracked image in `layout`. Like
/// [`move_range`], and when the subresource is already in that writable
/// attachment layout — an earlier pass of this frame rendered it, or an
/// earlier frame did and may still be in flight on the window path — a
/// barrier with an unchanged layout orders this pass after those writes.
/// Its source scope is the attachment stages with their writes, which is
/// also what carries a previous frame's work into this one: a pipeline
/// barrier's first scope is everything earlier in submission order.
fn attach_range(
    state: &mut FrameState,
    image: &Rc<ImageInner>,
    range: SubRange,
    layout: vk::ImageLayout,
) {
    let before = state.barriers.len();
    move_range(state, image, range, layout);
    if state.barriers.len() == before && attachment_writes(layout) {
        state.barriers.push(image.barrier(range, layout, layout));
    }
}

/// Move some subresources of a tracked image to `layout`, queueing the
/// barriers and journaling each change.
fn move_range(
    state: &mut FrameState,
    image: &Rc<ImageInner>,
    range: SubRange,
    layout: vk::ImageLayout,
) {
    let FrameState {
        barriers, journal, ..
    } = state;
    image.transition(range, layout, barriers, &mut |index, old| {
        journal.push((Rc::clone(image), u32::try_from(index).unwrap_or(0), old));
    });
}

/// Record every image upload queued on the device
/// ([`Image::write_deferred`](crate::Image::write_deferred)) at the top
/// of the frame, ahead of its passes. The queue itself is left alone: it
/// empties when the frame is committed, so a frame that never reaches
/// the GPU loses none of it.
///
/// # Safety
///
/// As [`record`]: `cmd` is recording, and `state` is the state of a slot
/// whose previous frame has ended (its staging buffer is rewritten here).
unsafe fn record_pending_uploads(
    shared: &Rc<DeviceShared>,
    cmd: vk::CommandBuffer,
    stamp: u64,
    state: &mut FrameState,
) {
    let pending = shared.pending_uploads.borrow();
    if pending.items.is_empty() {
        return;
    }
    let needed = pending.bytes.len();
    if let Err(error) = FrameStaging::fit(&mut state.staging, shared, needed) {
        state.image_staging_error = Some(error);
        return;
    }
    let Some(staging) = state.staging.as_ref() else {
        return;
    };
    let staging_buffer = staging.buffer;
    // SAFETY: the mapping is `staging.capacity >= needed` bytes; no
    // submit reads it (the slot's previous frame has ended, by the
    // caller's contract); the memory is HOST_COHERENT; the source is the
    // queue's own vector, which cannot overlap a device mapping.
    unsafe {
        core::ptr::copy_nonoverlapping(pending.bytes.as_ptr(), staging.mapped, needed);
    }
    state.barriers.clear();
    state.uploads.clear();
    for item in &pending.items {
        // Skipped: a write a later one covers, and an image dropped since
        // it was queued.
        if item.dead {
            continue;
        }
        if let Some(image) = item.image.upgrade() {
            hold!(state, stamp, Image, &image);
            move_range(
                state,
                &image,
                ImageInner::one(item.region.mip, item.region.layer),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            );
            state.uploads.push((image, item.region, item.copy()));
        }
    }
    drop(pending);
    let device = &shared.device;
    // SAFETY: category 2 (ash dispatch) for every call below: the device
    // and command buffer are live (the caller's contract); the staging
    // buffer and every image are live (`state` holds them); each copy
    // was checked against its image when it was queued and reads inside
    // the bytes just written; the infos are locals.
    unsafe {
        if !state.barriers.is_empty() {
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&state.barriers),
            );
        }
        // Two copies into the same texels are ordered by a barrier
        // between them; copies that do not overlap need none.
        let mut since = 0usize;
        for at in 0..state.uploads.len() {
            let overlapping = (since..at).any(|earlier| {
                Rc::ptr_eq(&state.uploads[earlier].0, &state.uploads[at].0)
                    && overlaps_earlier(
                        &[state.uploads[earlier].1, state.uploads[at].1],
                        0,
                        1,
                        &|_, _| true,
                    )
            });
            if overlapping {
                let order = [write_after_write()];
                device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().memory_barriers(&order),
                );
                since = at;
            }
            let (image, _, copy) = &state.uploads[at];
            device.cmd_copy_buffer_to_image(
                cmd,
                staging_buffer,
                image.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                core::slice::from_ref(copy),
            );
        }
    }
    state.barriers.clear();
    for index in 0..state.uploads.len() {
        let image = Rc::clone(&state.uploads[index].0);
        let region = state.uploads[index].1;
        let resting = image.sampled_layout();
        move_range(
            state,
            &image,
            ImageInner::one(region.mip, region.layer),
            resting,
        );
    }
    // SAFETY: as above.
    unsafe {
        if !state.barriers.is_empty() {
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&state.barriers),
            );
        }
    }
    state.uploads.clear();
    state.carries_uploads = true;
}

/// One subresource a pass renders into, for the sampled-while-attached
/// check.
#[derive(Clone, Copy)]
struct Attached {
    image: *const ImageInner,
    mip: u32,
    layer: u32,
    read_only: bool,
}

/// The most subresources one pass attaches: its colour targets, their
/// resolves, depth and its resolve.
const MAX_PASS_ATTACHMENTS: usize = 2 * MAX_COLOR_TARGETS + 2;

/// What the checked targets of a pass add up to.
struct PassShape {
    color_formats: [Option<Format>; MAX_COLOR_TARGETS],
    depth_format: Option<Format>,
    depth_read_only: bool,
    samples: u32,
    attached: [Attached; MAX_PASS_ATTACHMENTS],
    attached_count: usize,
    /// Whether a target of this pass is the surface.
    surface_attached: bool,
    /// This pass's identity in the check walk.
    stamp: u64,
}

/// The frame being checked: what it is rendered on and by whom.
struct Checking<'c> {
    shared: &'c Rc<DeviceShared>,
    surface_extent: Extent,
    surface_format: Format,
    owner: &'c TargetLife,
    /// This frame's identity in the check walk.
    stamp: u64,
    surface_used: bool,
}

impl Checking<'_> {
    /// Whether loading `image`'s subresource reads something a frame or
    /// an upload put there.
    fn loadable(&self, image: &ImageInner, mip: u32, layer: u32) -> bool {
        image.layout_of(mip, layer) != vk::ImageLayout::UNDEFINED
            || image.touched.get() == self.stamp
            || image.queued.get()
    }

    /// Check one target of a pass and note it in `shape`. `resolve_of`
    /// is the size and format of the multisampled target this one
    /// resolves, when it is a resolve target.
    fn target(
        &mut self,
        shape: &mut PassShape,
        extent: &mut Option<Extent>,
        target: &Target,
        load: Option<LoadOp>,
        resolve_of: Option<(Extent, Format)>,
        read_only: bool,
    ) -> Result<(Extent, Format, u32), &'static str> {
        let Some(resolved) = resolve_target(
            target,
            vk::ImageView::null(),
            self.surface_extent,
            self.surface_format,
        ) else {
            return Err(
                "a pass target must be a render-target image and name a mip level and layer it has",
            );
        };
        if let Some((image, mip, layer)) = resolved.image {
            if !Rc::ptr_eq(&image.shared, self.shared) {
                return Err("an image and its target come from different devices");
            }
            if matches!(load, Some(LoadOp::Load)) && !self.loadable(image, mip, layer) {
                return Err("a target loads an image nothing was ever written or rendered into");
            }
            let entry = Attached {
                image: Rc::as_ptr(image),
                mip,
                layer,
                read_only,
            };
            let taken = shape.attached[..shape.attached_count]
                .iter()
                .any(|held| held.image == entry.image && held.mip == mip && held.layer == layer);
            if taken {
                return Err("a pass attaches one image subresource twice");
            }
            shape.attached[shape.attached_count] = entry;
            shape.attached_count += 1;
            image.attached.set(shape.stamp);
        } else {
            if shape.surface_attached {
                return Err("a pass attaches the surface twice");
            }
            shape.surface_attached = true;
            if matches!(load, Some(LoadOp::Load)) && !self.surface_used {
                return Err(
                    "the surface holds nothing at the start of a frame: its first pass \
                     cannot load it",
                );
            }
            self.surface_used = true;
        }
        if let Some((source_extent, source_format)) = resolve_of {
            if resolved.samples != 1
                || resolved.extent != source_extent
                || resolved.format != source_format
            {
                return Err(
                    "a resolve target is single-sampled, with the size and format of what it \
                     resolves",
                );
            }
        } else {
            if extent.is_some_and(|seen| seen != resolved.extent) {
                return Err("every target of a pass has the same size");
            }
            if shape.samples != 0 && shape.samples != resolved.samples {
                return Err("every target of a pass has the same sample count");
            }
            *extent = Some(resolved.extent);
            shape.samples = resolved.samples;
        }
        Ok((resolved.extent, resolved.format, resolved.samples))
    }

    /// Check the targets of `pass`.
    fn pass(&mut self, pass: &FramePass<'_>) -> Result<PassShape, &'static str> {
        if let Some(fault) = pass.fault {
            return Err(fault);
        }
        let mut shape = PassShape {
            color_formats: [None; MAX_COLOR_TARGETS],
            depth_format: None,
            depth_read_only: false,
            samples: 0,
            attached: [Attached {
                image: core::ptr::null(),
                mip: 0,
                layer: 0,
                read_only: false,
            }; MAX_PASS_ATTACHMENTS],
            attached_count: 0,
            surface_attached: false,
            stamp: self.shared.next_serial(),
        };
        if pass.color_count > self.shared.caps.limits.max_color_targets as usize {
            return Err("more colour targets than Limits::max_color_targets");
        }
        let mut extent = None;
        for (index, target) in pass.color.iter().take(pass.color_count).enumerate() {
            let Some(target) = target else { continue };
            let (target_extent, format, samples) = self.target(
                &mut shape,
                &mut extent,
                &target.target,
                Some(target.load),
                None,
                false,
            )?;
            if format.is_depth() {
                return Err("a colour target needs a colour format");
            }
            shape.color_formats[index] = Some(format);
            if let Some(resolve) = &target.resolve {
                if samples == 1 {
                    return Err("only a multisampled target is resolved");
                }
                self.target(
                    &mut shape,
                    &mut extent,
                    resolve,
                    None,
                    Some((target_extent, format)),
                    false,
                )?;
            }
        }
        if let Some(depth) = &pass.depth {
            let target = Target::Image {
                image: depth.image.clone(),
                mip: depth.mip,
                layer: depth.layer,
            };
            let (target_extent, format, samples) = self.target(
                &mut shape,
                &mut extent,
                &target,
                Some(depth.load),
                None,
                depth.read_only,
            )?;
            if !format.is_depth() {
                return Err("a depth target needs a depth format");
            }
            if depth.read_only && !matches!(depth.load, LoadOp::Load) {
                return Err("a read-only depth target loads what the image holds");
            }
            if let LoadOp::Clear(ClearValue::Depth(value)) = depth.load
                && !(0.0..=1.0).contains(&value)
            {
                return Err("a depth clear lies outside 0..=1");
            }
            shape.depth_format = Some(format);
            shape.depth_read_only = depth.read_only;
            if let Some(resolve) = &depth.resolve {
                if samples == 1 {
                    return Err("only a multisampled target is resolved");
                }
                self.target(
                    &mut shape,
                    &mut extent,
                    &Target::image(resolve),
                    None,
                    Some((target_extent, format)),
                    false,
                )?;
            }
        }
        if extent.is_none() {
            return Err("a pass needs at least one target");
        }
        Ok(shape)
    }

    /// Check a buffer a draw or a bind group reads this frame.
    fn buffer(&self, buffer: &BufferInner) -> Result<(), &'static str> {
        if !Rc::ptr_eq(&buffer.shared, self.shared) {
            return Err("a buffer and its target come from different devices");
        }
        if buffer.retired.get() {
            return Err(
                "a draw or bind group names a stream buffer that was replaced when its stream \
                 grew; rebuild it after Stream::prepare",
            );
        }
        if buffer.slot_stride != 0 && buffer.held_by_another(self.owner) {
            return Err(
                "a per-frame buffer belongs to one live target; another target that is still \
                 alive used it",
            );
        }
        Ok(())
    }

    /// Check the images and buffers of a bind group against the pass.
    fn group(&self, group: &BindGroupInner, shape: &PassShape) -> Result<(), &'static str> {
        if !Rc::ptr_eq(&group.shared, self.shared) {
            return Err("a bind group and its target come from different devices");
        }
        for buffer in &group.buffers {
            self.buffer(buffer)?;
        }
        for (image, range) in &group.images {
            if image.attached.get() == shape.stamp {
                let clash = shape.attached[..shape.attached_count].iter().any(|held| {
                    held.image == Rc::as_ptr(image)
                        && !held.read_only
                        && range.holds(held.mip, held.layer)
                });
                if clash {
                    return Err(
                        "a pass samples an image subresource it also renders into; only a \
                         read-only depth target may be both",
                    );
                }
            }
            if !image.any_defined(*range)
                && image.touched.get() != self.stamp
                && !image.queued.get()
            {
                return Err("a pass samples an image nothing was ever written or rendered into");
            }
        }
        Ok(())
    }

    /// Check a pipeline against the pass it draws in.
    fn pipeline(
        &self,
        pipeline: &GraphicsPipelineInner,
        shape: &PassShape,
    ) -> Result<(), &'static str> {
        if !Rc::ptr_eq(&pipeline.shared, self.shared) {
            return Err("a pipeline and its target come from different devices");
        }
        if pipeline.color_formats != shape.color_formats {
            return Err("a pipeline's colour target formats must equal its pass's");
        }
        if pipeline.depth_format != shape.depth_format {
            return Err(
                "a pipeline's depth format must equal its pass's; declare depth state with \
                 Compare::Always and no write to ignore depth in a pass that has it",
            );
        }
        if pipeline.samples != shape.samples {
            return Err("a pipeline's sample count must equal its pass's");
        }
        if shape.depth_read_only && (pipeline.depth_write || pipeline.stencil_writes) {
            return Err(
                "a pipeline that writes depth or stencil cannot draw in a pass whose depth \
                 target is read-only",
            );
        }
        Ok(())
    }

    /// Check one draw: what it binds, and every range it reads against
    /// the buffer it reads it from.
    #[expect(
        clippy::too_many_lines,
        reason = "one list of contracts, each a refusal with the message that names it"
    )]
    fn draw(&self, draw: &Draw, push: &[u8], shape: &PassShape) -> Result<(), &'static str> {
        if let Some(fault) = draw.fault {
            return Err(fault);
        }
        let pipeline = &draw.pipeline;
        if draw.push_len != pipeline.push_constant_bytes
            || draw.push_offset as usize + draw.push_len as usize > push.len()
        {
            return Err("a draw carries exactly the push-constant bytes its pipeline declares");
        }
        let align = self.shared.caps.limits.uniform_offset_alignment.max(1);
        let mut offset_at = 0usize;
        for (set, layout) in pipeline.group_layouts.iter().enumerate() {
            let Some(group) = &draw.groups[set] else {
                return Err("a draw binds a group for every set its pipeline declares");
            };
            if !Rc::ptr_eq(&group.layout, layout) && group.layout.entries != layout.entries {
                return Err("a bind group does not match the layout its pipeline declares");
            }
            let count = draw.dynamic_counts[set] as usize;
            if count != layout.dynamic_count as usize || count != group.dynamic_room.len() {
                return Err("a draw supplies one per-draw offset per dynamic entry of the set");
            }
            for (room, offset) in group
                .dynamic_room
                .iter()
                .zip(&draw.dynamic_offsets[offset_at..offset_at + count])
            {
                if offset > room || !offset.is_multiple_of(align) {
                    return Err("a per-draw offset must be a multiple of \
                         Limits::uniform_offset_alignment and keep its block inside its buffer");
                }
            }
            offset_at += count;
            if group.check_stamp.get() != shape.stamp {
                self.group(group, shape)?;
                group.check_stamp.set(shape.stamp);
            }
        }
        let non_indexed = draw.index_stream.is_none()
            && draw
                .mesh
                .as_ref()
                .is_none_or(|mesh| draw.vertex_range.is_some() || mesh.index_count == 0);
        let vertex_end = |fallback: u32| {
            let (first, count) = draw.vertex_range.unwrap_or((0, fallback));
            u64::from(first) + u64::from(count)
        };
        let instance_end = u64::from(draw.first_instance) + u64::from(draw.instance_count);
        for slot in 0..pipeline.stream_count as usize {
            let per_instance = pipeline.stream_instance[slot];
            let stride = u64::from(pipeline.stream_strides[slot]).max(1);
            let (records, fallback) = match (&draw.streams[slot], &draw.mesh) {
                (Some((buffer, offset)), _) => {
                    self.buffer(buffer)?;
                    let Some(bytes) = (buffer.capacity as u64).checked_sub(u64::from(*offset))
                    else {
                        return Err("a vertex stream offset lies past the end of its buffer");
                    };
                    (bytes / stride, 0)
                }
                (None, Some(mesh)) if slot == 0 => {
                    if mesh.vertex_stride != pipeline.stream_strides[0] {
                        return Err(
                            "the mesh's vertex stride is not the stride vertex slot 0 declares",
                        );
                    }
                    (u64::from(mesh.vertex_count), mesh.vertex_count)
                }
                _ => return Err("a vertex slot the pipeline declares is fed by nothing"),
            };
            if per_instance {
                if instance_end > records {
                    return Err("an instance range reaches past the end of its vertex slot");
                }
            } else if non_indexed && vertex_end(fallback) > records {
                return Err("a vertex range reaches past the end of its vertex slot");
            }
        }
        if let Some((buffer, offset, format)) = &draw.index_stream {
            self.buffer(buffer)?;
            let Some((first, count)) = draw.index_range else {
                return Err("a draw over an index stream names its index range");
            };
            let offset = u64::from(*offset);
            if !offset.is_multiple_of(format.bytes()) {
                return Err("an index stream offset is not a multiple of the index width");
            }
            let end = offset + (u64::from(first) + u64::from(count)) * format.bytes();
            if end > buffer.capacity as u64 {
                return Err("an index range reaches past the end of its index stream");
            }
        } else if let Some(mesh) = &draw.mesh {
            if !Rc::ptr_eq(&mesh.shared, self.shared) {
                return Err("a mesh and its target come from different devices");
            }
            if let (false, Some((first, count))) = (non_indexed, draw.index_range)
                && u64::from(first) + u64::from(count) > u64::from(mesh.index_count)
            {
                return Err("an index range reaches past the end of its mesh");
            }
        } else if draw.vertex_range.is_none() {
            return Err("a draw without a mesh or an index stream names its vertex range");
        }
        if let Some(viewport) = draw.viewport {
            // The adapter's own viewport limits: a size no larger than
            // `maxViewportDimensions`, every edge inside
            // `viewportBoundsRange` (a flipped viewport's height is
            // negative, so its far edge is `y + height`). Written so that
            // NaN fails every comparison.
            let caps = &self.shared.caps;
            let [low, high] = caps.viewport_bounds;
            let inside = |value: f32| value >= low && value <= high;
            let sound = viewport.width > 0.0
                && viewport.width <= caps.max_viewport[0]
                && viewport.height.abs() > 0.0
                && viewport.height.abs() <= caps.max_viewport[1]
                && inside(viewport.x)
                && inside(viewport.y)
                && inside(viewport.x + viewport.width)
                && inside(viewport.y + viewport.height)
                && (0.0..=1.0).contains(&viewport.min_depth)
                && (0.0..=1.0).contains(&viewport.max_depth);
            if !sound {
                return Err(
                    "a viewport is finite and non-empty, no larger than the adapter's \
                     maxViewportDimensions, with every edge inside its viewportBoundsRange and \
                     depths in 0..=1",
                );
            }
        }
        Ok(())
    }
}

/// Check a whole frame before anything is done with it — no buffer is
/// written, no upload consumed, no layout moved, no GPU call made — and
/// in every build profile. The message names the first rule broken.
///
/// What is checked is everything the recorder relies on: targets exist
/// and agree in size and sample count, pipelines match their passes,
/// every declared set and vertex slot is fed, and every range a draw
/// reads lies inside the buffer it reads it from. What cannot be checked
/// without reading the data — the index values of a stream, base-vertex
/// arithmetic — is bounded by the device's robust buffer access instead.
pub(crate) fn check_frame(
    shared: &Rc<DeviceShared>,
    frame: &Frame<'_>,
    surface_extent: Extent,
    surface_format: Format,
    owner: &TargetLife,
) -> Result<(), &'static str> {
    let mut checking = Checking {
        shared,
        surface_extent,
        surface_format,
        owner,
        stamp: shared.next_serial(),
        surface_used: false,
    };
    for write in frame.writes {
        let Some(buffer) = write.buffer else { continue };
        checking.buffer(&buffer.inner)?;
        if write
            .offset
            .checked_add(write.bytes.len())
            .is_none_or(|end| end > buffer.inner.capacity)
        {
            return Err("a buffer write reaches past the buffer's per-frame capacity");
        }
    }
    for pass in frame.passes {
        let shape = checking.pass(pass)?;
        let mut last_pipeline: *const GraphicsPipelineInner = core::ptr::null();
        for (draw, push) in pass.draw_iter() {
            let pipeline = Rc::as_ptr(&draw.pipeline);
            if pipeline != last_pipeline {
                checking.pipeline(&draw.pipeline, &shape)?;
                last_pipeline = pipeline;
            }
            checking.draw(draw, push, &shape)?;
        }
        // What this pass rendered is defined for the passes after it.
        for target in pass.color.iter().take(pass.color_count).flatten() {
            for touched in [Some(&target.target), target.resolve.as_ref()] {
                if let Some(Target::Image { image, .. }) = touched {
                    image.inner.touched.set(checking.stamp);
                }
            }
        }
        if let Some(depth) = &pass.depth {
            depth.image.inner.touched.set(checking.stamp);
            if let Some(resolve) = &depth.resolve {
                resolve.inner.touched.set(checking.stamp);
            }
        }
    }
    Ok(())
}

/// Record `frame` into `cmd`, between the caller's begin and end.
///
/// Emits every layout transition the frame needs, including the one that
/// leaves the surface in `surface.final_layout`. The frame must have
/// passed [`check_frame`]; the caller must already have copied its
/// buffer writes ([`write_buffers`]) with the same [`FrameSlot`], and
/// must call [`FrameState::commit`] once the commands are submitted or
/// [`FrameState::roll_back`] if they never are.
///
/// # Safety
///
/// `cmd` is in the recording state and belongs to `shared`'s device; the
/// surface handles are live; the frame passed [`check_frame`] against
/// this surface; `slot`'s previous frame has ended and `state` is that
/// slot's state.
#[expect(
    clippy::too_many_lines,
    reason = "one recorded command stream; the pass walk, barriers and draw loop read top to bottom"
)]
pub(crate) unsafe fn record(
    shared: &Rc<DeviceShared>,
    cmd: vk::CommandBuffer,
    frame: &Frame<'_>,
    surface: &SurfaceInfo,
    at: FrameSlot<'_>,
    state: &mut FrameState,
) {
    let FrameSlot { slot, owner, stamp } = at;
    let device = &shared.device;
    let mut surface_track = SurfaceTrack {
        layout: vk::ImageLayout::UNDEFINED,
    };
    // SAFETY: this function's own contract is the callee's.
    unsafe {
        record_buffer_uploads(shared, cmd, stamp, state);
        record_pending_uploads(shared, cmd, stamp, state);
    }
    for pass in frame.passes {
        let pass_stamp = shared.next_serial();
        state.barriers.clear();

        // Attachments: resolve them and queue their transitions.
        let mut color_infos = [vk::RenderingAttachmentInfo::default(); MAX_COLOR_TARGETS];
        let mut extent = surface.extent;
        let attach = |state: &mut FrameState,
                      surface_track: &mut SurfaceTrack,
                      target: &Target,
                      layout: vk::ImageLayout|
         -> (vk::ImageView, Extent) {
            let Some(resolved) =
                resolve_target(target, surface.view, surface.extent, surface.format)
            else {
                return (vk::ImageView::null(), surface.extent);
            };
            if let Some((image, mip, layer)) = resolved.image {
                hold!(state, stamp, Image, image);
                attach_range(state, image, ImageInner::one(mip, layer), layout);
            } else if let Some(barrier) = surface_track.attach(surface, layout) {
                state.barriers.push(barrier);
            }
            (resolved.view, resolved.extent)
        };
        for (index, target) in pass.color.iter().take(pass.color_count).enumerate() {
            let Some(target) = target else { continue };
            let color_layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
            let (view, target_extent) =
                attach(state, &mut surface_track, &target.target, color_layout);
            extent = target_extent;
            let mut info = vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(color_layout)
                .load_op(target.load.to_vk())
                .store_op(target.store.to_vk())
                .clear_value(clear_color(target.load));
            if let Some(resolve) = &target.resolve {
                let (resolve_view, _) = attach(state, &mut surface_track, resolve, color_layout);
                info = info
                    .resolve_mode(vk::ResolveModeFlags::AVERAGE)
                    .resolve_image_view(resolve_view)
                    .resolve_image_layout(color_layout);
            }
            color_infos[index] = info;
        }
        let mut depth_info = None;
        if let Some(depth) = &pass.depth {
            let image = &depth.image.inner;
            let layout = if depth.read_only {
                vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL
            } else {
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
            };
            hold!(state, stamp, Image, image);
            attach_range(
                state,
                image,
                ImageInner::one(depth.mip, depth.layer),
                layout,
            );
            extent = image.mip_extent(depth.mip);
            let mut info = vk::RenderingAttachmentInfo::default()
                .image_view(
                    image
                        .attachment_view(depth.mip, depth.layer)
                        .unwrap_or_default(),
                )
                .image_layout(layout)
                .load_op(depth.load.to_vk())
                .store_op(if depth.read_only {
                    vk::AttachmentStoreOp::NONE
                } else {
                    depth.store.to_vk()
                })
                .clear_value(clear_depth(depth.load));
            if let Some(resolve) = &depth.resolve {
                let destination = &resolve.inner;
                let resolve_layout = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
                hold!(state, stamp, Image, destination);
                attach_range(state, destination, ImageInner::one(0, 0), resolve_layout);
                info = info
                    .resolve_mode(vk::ResolveModeFlags::SAMPLE_ZERO)
                    .resolve_image_view(destination.attachment_view(0, 0).unwrap_or_default())
                    .resolve_image_layout(resolve_layout);
            }
            depth_info = Some((info, image.desc.format.has_stencil()));
        }

        // The draws' resources: retain them, and move everything a group
        // samples into its read layout. The frame check proved that no
        // sampled range holds a subresource this pass writes.
        for (draw, _) in pass.draw_iter() {
            hold!(state, stamp, Pipeline, &draw.pipeline);
            if let Some(mesh) = &draw.mesh {
                hold!(state, stamp, Mesh, mesh);
            }
            for (buffer, _) in draw.streams.iter().flatten() {
                hold_buffer(state, stamp, owner, buffer);
            }
            if let Some((buffer, ..)) = &draw.index_stream {
                hold_buffer(state, stamp, owner, buffer);
            }
            for group in draw.groups.iter().flatten() {
                if group.pass_stamp.get() == pass_stamp {
                    continue;
                }
                group.pass_stamp.set(pass_stamp);
                hold!(state, stamp, Group, group);
                for buffer in &group.buffers {
                    hold_buffer(state, stamp, owner, buffer);
                }
                for (image, range) in &group.images {
                    move_range(state, image, *range, image.sampled_layout());
                }
            }
        }

        // SAFETY: category 2 (ash dispatch) for every call below: the device,
        // command buffer, views, pipelines, sets and buffers are live
        // (the caller's contract, and `state.held` for everything the
        // frame names); the crate is single-threaded; every info struct
        // is a local outliving its call.
        unsafe {
            if !state.barriers.is_empty() {
                device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&state.barriers),
                );
            }
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D {
                    width: extent.width,
                    height: extent.height,
                },
            };
            let mut rendering = vk::RenderingInfo::default()
                .render_area(area)
                .layer_count(1)
                .color_attachments(&color_infos[..pass.color_count]);
            if let Some((info, has_stencil)) = &depth_info {
                rendering = rendering.depth_attachment(info);
                if *has_stencil {
                    rendering = rendering.stencil_attachment(info);
                }
            }
            device.cmd_begin_rendering(cmd, &rendering);

            // Extents are far below f32's exact-integer range.
            #[allow(clippy::cast_precision_loss)]
            let full_viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let mut viewport_is_full = false;
            let mut scissor_is_full = false;
            let mut bound_pipeline = vk::Pipeline::null();
            let mut bound_layout = vk::PipelineLayout::null();
            let mut bound_sets =
                [(vk::DescriptorSet::null(), [0u32; MAX_DYNAMIC_OFFSETS]); MAX_BIND_GROUPS];
            let mut bound_vertex = [(vk::Buffer::null(), 0u64); MAX_VERTEX_STREAMS];
            let mut bound_index = (vk::Buffer::null(), 0u64, vk::IndexType::NONE_KHR);
            let mut bound_stencil: Option<u32> = None;
            let slot_u64 = slot as u64;

            for (draw, push) in pass.draw_iter() {
                let pipeline = &draw.pipeline;
                if pipeline.pipeline != bound_pipeline {
                    device.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.pipeline,
                    );
                    bound_pipeline = pipeline.pipeline;
                    if pipeline.layout != bound_layout {
                        // A different layout may disturb every bound set.
                        bound_layout = pipeline.layout;
                        bound_sets = [(vk::DescriptorSet::null(), [0; MAX_DYNAMIC_OFFSETS]);
                            MAX_BIND_GROUPS];
                    }
                    if !pipeline.stencil {
                        // A pipeline whose stencil reference is static
                        // overwrites the dynamic one: the next stencil
                        // pipeline must set it again, whatever it was.
                        bound_stencil = None;
                    }
                }
                match draw.viewport {
                    Some(viewport) => {
                        device.cmd_set_viewport(
                            cmd,
                            0,
                            &[vk::Viewport {
                                x: viewport.x,
                                y: viewport.y,
                                width: viewport.width,
                                height: viewport.height,
                                min_depth: viewport.min_depth,
                                max_depth: viewport.max_depth,
                            }],
                        );
                        viewport_is_full = false;
                    }
                    None if !viewport_is_full => {
                        device.cmd_set_viewport(cmd, 0, &[full_viewport]);
                        viewport_is_full = true;
                    }
                    None => {}
                }
                match draw.scissor {
                    Some(scissor) => {
                        // Clamped to the target: a caller clipping to a
                        // partly off-screen rectangle means the visible
                        // part of it.
                        let x = scissor.x.min(extent.width);
                        let y = scissor.y.min(extent.height);
                        device.cmd_set_scissor(
                            cmd,
                            0,
                            &[vk::Rect2D {
                                offset: vk::Offset2D {
                                    x: i32::try_from(x).unwrap_or(i32::MAX),
                                    y: i32::try_from(y).unwrap_or(i32::MAX),
                                },
                                extent: vk::Extent2D {
                                    width: scissor.width.min(extent.width - x),
                                    height: scissor.height.min(extent.height - y),
                                },
                            }],
                        );
                        scissor_is_full = false;
                    }
                    None if !scissor_is_full => {
                        device.cmd_set_scissor(cmd, 0, &[area]);
                        scissor_is_full = true;
                    }
                    None => {}
                }
                if pipeline.stencil && bound_stencil != Some(draw.stencil_reference) {
                    device.cmd_set_stencil_reference(
                        cmd,
                        vk::StencilFaceFlags::FRONT_AND_BACK,
                        draw.stencil_reference,
                    );
                    bound_stencil = Some(draw.stencil_reference);
                }
                let mut offset_at = 0usize;
                for (set, group) in draw
                    .groups
                    .iter()
                    .enumerate()
                    .take(pipeline.group_layouts.len())
                {
                    let count = draw.dynamic_counts[set] as usize;
                    let Some(group) = group else {
                        offset_at += count;
                        continue;
                    };
                    let mut offsets = [0u32; MAX_DYNAMIC_OFFSETS];
                    offsets[..count]
                        .copy_from_slice(&draw.dynamic_offsets[offset_at..offset_at + count]);
                    offset_at += count;
                    let handle = group.sets[slot];
                    if bound_sets[set] != (handle, offsets) {
                        device.cmd_bind_descriptor_sets(
                            cmd,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            u32::try_from(set).unwrap_or(0),
                            &[handle],
                            &offsets[..count],
                        );
                        bound_sets[set] = (handle, offsets);
                    }
                }
                let push_start = draw.push_offset as usize;
                if pipeline.push_constant_bytes > 0
                    && let Some(bytes) = push.get(push_start..push_start + draw.push_len as usize)
                {
                    device.cmd_push_constants(
                        cmd,
                        pipeline.layout,
                        vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                        0,
                        bytes,
                    );
                }
                if let Some(mesh) = &draw.mesh
                    && draw.streams[0].is_none()
                    && bound_vertex[0] != (mesh.buffer, 0)
                {
                    device.cmd_bind_vertex_buffers(cmd, 0, &[mesh.buffer], &[0]);
                    bound_vertex[0] = (mesh.buffer, 0);
                }
                for (stream_slot, stream) in draw.streams.iter().enumerate() {
                    let Some((buffer, offset)) = stream else {
                        continue;
                    };
                    let at = slot_u64 * buffer.slot_stride + u64::from(*offset);
                    if bound_vertex[stream_slot] != (buffer.buffer, at) {
                        device.cmd_bind_vertex_buffers(
                            cmd,
                            u32::try_from(stream_slot).unwrap_or(0),
                            &[buffer.buffer],
                            &[at],
                        );
                        bound_vertex[stream_slot] = (buffer.buffer, at);
                    }
                }
                let index_source = match (&draw.index_stream, &draw.mesh) {
                    (Some((buffer, offset, format)), _) => Some((
                        buffer.buffer,
                        slot_u64 * buffer.slot_stride + u64::from(*offset),
                        format.to_vk(),
                        draw.index_range.unwrap_or((0, 0)),
                    )),
                    (None, Some(mesh)) if mesh.index_count > 0 && draw.vertex_range.is_none() => {
                        Some((
                            mesh.buffer,
                            mesh.index_offset,
                            mesh.index_type,
                            draw.index_range.unwrap_or((0, mesh.index_count)),
                        ))
                    }
                    _ => None,
                };
                if let Some((buffer, offset, index_type, (first, count))) = index_source {
                    if bound_index != (buffer, offset, index_type) {
                        device.cmd_bind_index_buffer(cmd, buffer, offset, index_type);
                        bound_index = (buffer, offset, index_type);
                    }
                    device.cmd_draw_indexed(
                        cmd,
                        count,
                        draw.instance_count,
                        first,
                        draw.base_vertex,
                        draw.first_instance,
                    );
                } else {
                    let (first, count) = draw
                        .vertex_range
                        .unwrap_or((0, draw.mesh.as_ref().map_or(0, |mesh| mesh.vertex_count)));
                    device.cmd_draw(cmd, count, draw.instance_count, first, draw.first_instance);
                }
            }
            device.cmd_end_rendering(cmd);
        }
    }

    // Leave the surface where the target wants it, whether or not a pass
    // touched it.
    if let Some(barrier) = surface_track.barrier_to(surface, surface.final_layout) {
        let barriers = [barrier];
        // SAFETY: category 2: device, command buffer and surface image
        // live by the caller's contract; the info is a local.
        unsafe {
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceDesc, DeviceError, ImageDesc, Validation};

    #[allow(clippy::print_stderr, reason = "a skipped test says why")]
    fn device() -> Result<Option<Device>, DeviceError> {
        match Device::new(&DeviceDesc {
            app_name: "renew-rhi-frame-unit",
            validation: Validation::IfAvailable,
        }) {
            Ok(device) => Ok(Some(device)),
            Err(DeviceError::LoaderUnavailable { message }) => {
                eprintln!("SKIP: no Vulkan runtime: {message}");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn written_by_attachments(barrier: &vk::ImageMemoryBarrier2<'_>) -> bool {
        barrier.src_access_mask.intersects(
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE
                | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE,
        )
    }

    /// An attachment that an earlier pass (or an earlier frame still in
    /// flight) left in the same writable layout gets a barrier anyway, its
    /// source scope the attachment writes; read layouts need none.
    ///
    /// Probed by attaching through `move_range` instead: the second
    /// attachment of each kind queues no barrier.
    #[test]
    fn an_attachment_rendered_again_in_its_layout_is_ordered_after_its_writes() {
        let Some(device) = device().expect("device bring-up") else {
            return;
        };
        let extent = Extent {
            width: 8,
            height: 8,
        };
        let color = device
            .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, extent))
            .expect("colour image");
        let depth = device
            .create_image(&ImageDesc::render_target(Format::Depth32Float, extent))
            .expect("depth image");
        let mut state = FrameState::default();
        let one = ImageInner::one(0, 0);
        for (image, layout) in [
            (&color.inner, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
            (
                &depth.inner,
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            ),
        ] {
            // First use: a real transition.
            state.barriers.clear();
            attach_range(&mut state, image, one, layout);
            assert_eq!(state.barriers.len(), 1);
            assert_eq!(state.barriers[0].old_layout, vk::ImageLayout::UNDEFINED);
            // A depth prepass then a main pass, a scene then an overlay,
            // or the next frame: same layout, still ordered.
            state.barriers.clear();
            attach_range(&mut state, image, one, layout);
            assert_eq!(
                state.barriers.len(),
                1,
                "{layout:?} attached again unordered"
            );
            let barrier = &state.barriers[0];
            assert_eq!((barrier.old_layout, barrier.new_layout), (layout, layout));
            assert!(written_by_attachments(barrier), "{barrier:?}");
            assert!(barrier.dst_access_mask.intersects(
                vk::AccessFlags2::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ
            ));
        }
        // Read-only layouts read after reads: nothing to order.
        let read_only = vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL;
        attach_range(&mut state, &depth.inner, one, read_only);
        state.barriers.clear();
        attach_range(&mut state, &depth.inner, one, read_only);
        move_range(
            &mut state,
            &color.inner,
            one,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        state.barriers.clear();
        move_range(
            &mut state,
            &color.inner,
            one,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        assert!(state.barriers.is_empty());
        state.roll_back();

        // The surface, loaded by a second pass.
        let surface = SurfaceInfo {
            image: vk::Image::null(),
            view: vk::ImageView::null(),
            extent,
            format: Format::Rgba8Unorm,
            final_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        };
        let mut track = SurfaceTrack {
            layout: vk::ImageLayout::UNDEFINED,
        };
        let attach = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        let first = track.attach(&surface, attach).expect("first use");
        assert_eq!(first.old_layout, vk::ImageLayout::UNDEFINED);
        let again = track
            .attach(&surface, attach)
            .expect("the overlay pass is ordered");
        assert_eq!((again.old_layout, again.new_layout), (attach, attach));
        assert!(written_by_attachments(&again));
    }

    /// The per-image "every subresource in one layout" summary agrees
    /// with a walk over the subresources through partial moves, whole
    /// moves and a roll-back, so the fast path never skips a barrier.
    ///
    /// Probed by leaving the summary in place on a partial move: the
    /// whole-image move afterwards queues no barrier for the moved layer.
    #[test]
    fn the_uniform_layout_summary_tracks_partial_moves() {
        let Some(device) = device().expect("device bring-up") else {
            return;
        };
        let image = device
            .create_image(
                &ImageDesc::render_target(
                    Format::Rgba8Unorm,
                    Extent {
                        width: 8,
                        height: 8,
                    },
                )
                .mips(3)
                .array(4),
            )
            .expect("array image");
        let inner = &image.inner;
        let mut state = FrameState::default();
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let color = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        // Whole image: one barrier, then nothing to move.
        move_range(&mut state, inner, inner.whole(), sampled);
        assert_eq!(state.barriers.len(), 1);
        state.barriers.clear();
        move_range(&mut state, inner, inner.whole(), sampled);
        assert!(state.barriers.is_empty());
        // One level of one layer rendered: the whole image is no longer
        // uniform, and sampling it all again moves exactly that one back.
        attach_range(&mut state, inner, ImageInner::one(1, 2), color);
        state.barriers.clear();
        move_range(&mut state, inner, inner.whole(), sampled);
        assert_eq!(state.barriers.len(), 1, "the rendered level moves back");
        assert_eq!(state.barriers[0].old_layout, color);
        assert_eq!(state.barriers[0].subresource_range.base_mip_level, 1);
        assert_eq!(state.barriers[0].subresource_range.base_array_layer, 2);
        state.barriers.clear();
        move_range(&mut state, inner, inner.whole(), sampled);
        assert!(state.barriers.is_empty());
        // A frame that never reached the queue puts every layout back,
        // and the summary does not outlive the layouts it summarised.
        state.roll_back();
        assert_eq!(inner.layout_of(1, 2), vk::ImageLayout::UNDEFINED);
        assert!(!inner.any_defined(inner.whole()));
        move_range(&mut state, inner, ImageInner::one(0, 0), sampled);
        assert!(inner.any_defined(inner.whole()));
        assert_eq!(inner.layout_of(2, 3), vk::ImageLayout::UNDEFINED);
        state.barriers.clear();
        move_range(&mut state, inner, inner.whole(), sampled);
        // Every subresource but the one already there.
        assert_eq!(state.barriers.len(), 11);
    }
}
