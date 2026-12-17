//! The general GPU image: a texture, a render target, or both.
//!
//! One type covers every shape the general frame path samples or renders
//! into — 2D, cube, 2D array and 3D; any [`Format`]; mip chains;
//! multisampled targets. Contents persist across frames. The image's
//! layout is tracked on the host in submission order, so the frame
//! recorder and the transfer lane can each move it where they need it
//! without the caller describing transitions.

use core::cell::Cell;
use std::rc::Rc;

use ash::vk;

use crate::config::Extent;
use crate::error::TargetError;
use crate::vk::device::{Device, DeviceShared};
use crate::vk::format::Format;
use crate::vk::offscreen::{creation, image_memory_type};
use crate::vk::texture::no_memory_type;

/// The dimensionality of an [`Image`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageKind {
    /// One 2D surface per mip level (`sampler2D`).
    D2,
    /// Six square faces, in +X, -X, +Y, -Y, +Z, -Z layer order
    /// (`samplerCube`).
    Cube,
    /// A stack of same-sized 2D layers (`sampler2DArray`).
    Array,
    /// A volume (`sampler3D`), for example a colour lookup table.
    D3,
}

/// How to create an [`Image`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ImageDesc {
    /// What each texel stores.
    pub format: Format,
    /// Width and height of mip level zero, in texels.
    pub extent: Extent,
    /// The dimensionality.
    pub kind: ImageKind,
    /// The number of layers: the layer count of an
    /// [`Array`](ImageKind::Array), six for a [`Cube`](ImageKind::Cube),
    /// one otherwise.
    pub layers: u32,
    /// The depth of a [`D3`](ImageKind::D3) image in texels; one
    /// otherwise.
    pub depth: u32,
    /// The number of mip levels, at least one.
    pub mip_levels: u32,
    /// Samples per texel: 1, or 4 for a multisampled render target.
    pub samples: u32,
    /// Whether passes can render into the image.
    pub render_target: bool,
}

impl ImageDesc {
    /// A sampled 2D texture with one mip level, filled by
    /// [`Image::write`].
    #[must_use]
    pub fn texture(format: Format, extent: Extent) -> Self {
        Self {
            format,
            extent,
            kind: ImageKind::D2,
            layers: 1,
            depth: 1,
            mip_levels: 1,
            samples: 1,
            render_target: false,
        }
    }

    /// A 2D render target that later passes can also sample and that can
    /// be read back.
    #[must_use]
    pub fn render_target(format: Format, extent: Extent) -> Self {
        Self {
            render_target: true,
            ..Self::texture(format, extent)
        }
    }

    /// Set the number of mip levels (clamped to the full chain at
    /// creation).
    #[must_use]
    pub fn mips(mut self, levels: u32) -> Self {
        self.mip_levels = levels.max(1);
        self
    }

    /// Ask for the full mip chain down to 1x1.
    #[must_use]
    pub fn full_mips(mut self) -> Self {
        self.mip_levels = u32::MAX;
        self
    }

    /// Make this a cube map: six square faces.
    #[must_use]
    pub fn cube(mut self) -> Self {
        self.kind = ImageKind::Cube;
        self.layers = 6;
        self.depth = 1;
        self
    }

    /// Make this a 2D array of `layers` layers.
    #[must_use]
    pub fn array(mut self, layers: u32) -> Self {
        self.kind = ImageKind::Array;
        self.layers = layers.max(1);
        self.depth = 1;
        self
    }

    /// Make this a 3D image `depth` texels deep.
    #[must_use]
    pub fn volume(mut self, depth: u32) -> Self {
        self.kind = ImageKind::D3;
        self.layers = 1;
        self.depth = depth.max(1);
        self
    }

    /// Set the sample count: 1, or 4 for a multisampled render target. A
    /// multisampled image cannot be sampled by a shader; resolve it into
    /// a single-sampled image at the end of the pass that renders it.
    #[must_use]
    pub fn samples(mut self, samples: u32) -> Self {
        self.samples = samples;
        self
    }
}

/// A run of mip levels and layers of an image, for sampling less than
/// the whole of it: one cascade of a shadow array, one face of a cube,
/// one level of a mip chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSlice {
    /// The first mip level seen.
    pub base_mip: u32,
    /// How many mip levels are seen; `u32::MAX` for every level from
    /// `base_mip` down.
    pub mip_count: u32,
    /// The first layer seen.
    pub base_layer: u32,
    /// How many layers are seen. One layer is sampled as a plain 2D
    /// image (`sampler2D`); several as an array.
    pub layer_count: u32,
}

impl ImageSlice {
    /// One layer (array layer or cube face) with all of its mip levels,
    /// sampled as a 2D image.
    #[must_use]
    pub const fn layer(layer: u32) -> Self {
        Self {
            base_mip: 0,
            mip_count: u32::MAX,
            base_layer: layer,
            layer_count: 1,
        }
    }

    /// One mip level of a 2D or 3D image: level 0 of the view is `level`
    /// of the image.
    #[must_use]
    pub const fn mip(level: u32) -> Self {
        Self {
            base_mip: level,
            mip_count: 1,
            base_layer: 0,
            layer_count: 1,
        }
    }

    /// Restrict the slice to `count` mip levels starting at `base`.
    #[must_use]
    pub const fn mips(mut self, base: u32, count: u32) -> Self {
        self.base_mip = base;
        self.mip_count = count;
        self
    }
}

/// The number of levels in a full mip chain for the given size.
pub(crate) fn full_mip_count(width: u32, height: u32, depth: u32) -> u32 {
    32 - width.max(height).max(depth).max(1).leading_zeros()
}

/// The Vulkan format for `format` when this adapter can create such an
/// image, `None` otherwise.
pub(crate) fn format_features(
    shared: &DeviceShared,
    format: Format,
    render_target: bool,
    samples: u32,
) -> Option<vk::Format> {
    let vk_format = format.to_vk(shared)?;
    if format.is_compressed() && (render_target || !shared.caps.limits.bc_textures) {
        return None;
    }
    // SAFETY: category 2 (ash dispatch): instance and physical device
    // live via the spine; the query has no failure mode.
    let features = unsafe {
        shared
            .instance
            .get_physical_device_format_properties(shared.physical, vk_format)
    }
    .optimal_tiling_features;
    let mut wanted = vk::FormatFeatureFlags::empty();
    if samples == 1 {
        wanted |= vk::FormatFeatureFlags::SAMPLED_IMAGE;
    }
    if render_target {
        wanted |= if format.is_depth() {
            vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT
        } else {
            vk::FormatFeatureFlags::COLOR_ATTACHMENT
        };
    }
    features.contains(wanted).then_some(vk_format)
}

/// The shared state behind an [`Image`].
pub(crate) struct ImageInner {
    pub(crate) shared: Rc<DeviceShared>,
    pub(crate) image: vk::Image,
    memory: vk::DeviceMemory,
    /// The whole image through its natural view type; what a bind group
    /// samples. Depth-stencil images expose only depth here.
    pub(crate) view: vk::ImageView,
    /// One 2D view per (mip, layer), at `mip * layers + layer`; present
    /// for render targets only.
    attachment_views: Vec<vk::ImageView>,
    pub(crate) desc: ImageDesc,
    pub(crate) vk_format: vk::Format,
    /// Whether the adapter can filter this format linearly.
    pub(crate) linear_filterable: bool,
    /// The layout of each subresource, at `mip * layers + layer`, once
    /// everything submitted so far has executed. Tracked per
    /// subresource so one level or layer can be rendered while another
    /// is sampled.
    layouts: Box<[Cell<vk::ImageLayout>]>,
    /// `Some(layout)` while every subresource is known to be in `layout`;
    /// `None` when they may differ. Lets a bind group over a large array
    /// or mip chain skip the per-subresource walk when nothing moves.
    every: Cell<Option<vk::ImageLayout>>,
    /// The last frame that retained this image.
    pub(crate) frame_stamp: Cell<u64>,
    /// The last checked pass that attached a subresource of this image.
    pub(crate) attached: Cell<u64>,
    /// The last checked frame in which a pass rendered into this image.
    pub(crate) touched: Cell<u64>,
    /// Whether an upload to this image is waiting in the deferred queue.
    pub(crate) queued: Cell<bool>,
}

/// A run of mip levels and layers of one image, resolved against it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SubRange {
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
    pub(crate) base_layer: u32,
    pub(crate) layer_count: u32,
}

impl SubRange {
    /// Whether the range holds the subresource (`mip`, `layer`).
    pub(crate) fn holds(&self, mip: u32, layer: u32) -> bool {
        mip >= self.base_mip
            && mip - self.base_mip < self.mip_count
            && layer >= self.base_layer
            && layer - self.base_layer < self.layer_count
    }
}

impl ImageInner {
    /// Every aspect the image has.
    pub(crate) fn aspect(&self) -> vk::ImageAspectFlags {
        self.desc.format.aspect()
    }

    /// Every level and layer, every aspect.
    pub(crate) fn full_range(&self) -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default()
            .aspect_mask(self.aspect())
            .base_mip_level(0)
            .level_count(self.desc.mip_levels)
            .base_array_layer(0)
            .layer_count(self.desc.layers)
    }

    /// The layout a shader reads this image in.
    pub(crate) fn sampled_layout(&self) -> vk::ImageLayout {
        if self.desc.format.is_depth() {
            vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL
        } else {
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        }
    }

    /// The view a pass attaches for one level of one layer, `None` when
    /// the image is not a render target or the subresource does not
    /// exist.
    pub(crate) fn attachment_view(&self, mip: u32, layer: u32) -> Option<vk::ImageView> {
        if mip >= self.desc.mip_levels || layer >= self.desc.layers {
            return None;
        }
        self.attachment_views
            .get((mip * self.desc.layers + layer) as usize)
            .copied()
    }

    /// The size of one mip level.
    pub(crate) fn mip_extent(&self, level: u32) -> Extent {
        Extent {
            width: (self.desc.extent.width >> level.min(31)).max(1),
            height: (self.desc.extent.height >> level.min(31)).max(1),
        }
    }

    /// The depth of one mip level (one for anything but a 3D image).
    pub(crate) fn mip_depth(&self, level: u32) -> u32 {
        (self.desc.depth >> level.min(31)).max(1)
    }
}

/// The pipeline stages and accesses that touch an image while it is in
/// `layout` — used as either side of a transition.
pub(crate) fn layout_masks(layout: vk::ImageLayout) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    let shaders = vk::PipelineStageFlags2::VERTEX_SHADER | vk::PipelineStageFlags2::FRAGMENT_SHADER;
    let depth_tests = vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS
        | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS;
    match layout {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        ),
        // A depth image attached for writing may also be the target of a
        // multisample resolve, and resolves — depth ones included — are
        // written at the colour-output stage.
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
            depth_tests | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ
                | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE
                | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        ),
        vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL => (
            depth_tests | shaders,
            vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ | vk::AccessFlags2::SHADER_SAMPLED_READ,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => {
            (shaders, vk::AccessFlags2::SHADER_SAMPLED_READ)
        }
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags2::ALL_TRANSFER,
            vk::AccessFlags2::TRANSFER_READ,
        ),
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::PipelineStageFlags2::ALL_TRANSFER,
            vk::AccessFlags2::TRANSFER_WRITE,
        ),
        // UNDEFINED (never used) and PRESENT_SRC (handed to the
        // presentation engine): nothing in a command buffer touches the
        // image there.
        _ => (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE),
    }
}

impl ImageInner {
    /// Every level and layer.
    pub(crate) fn whole(&self) -> SubRange {
        SubRange {
            base_mip: 0,
            mip_count: self.desc.mip_levels,
            base_layer: 0,
            layer_count: self.desc.layers,
        }
    }

    /// One level of one layer.
    pub(crate) fn one(mip: u32, layer: u32) -> SubRange {
        SubRange {
            base_mip: mip,
            mip_count: 1,
            base_layer: layer,
            layer_count: 1,
        }
    }

    /// A public slice resolved against this image, `None` when it names
    /// levels or layers the image does not have.
    pub(crate) fn resolve(&self, slice: ImageSlice) -> Option<SubRange> {
        let desc = &self.desc;
        if slice.base_mip >= desc.mip_levels || slice.mip_count == 0 || slice.layer_count == 0 {
            return None;
        }
        let mip_count = if slice.mip_count == u32::MAX {
            desc.mip_levels - slice.base_mip
        } else {
            slice.mip_count
        };
        let fits = mip_count <= desc.mip_levels - slice.base_mip
            && slice
                .base_layer
                .checked_add(slice.layer_count)
                .is_some_and(|end| end <= desc.layers);
        fits.then_some(SubRange {
            base_mip: slice.base_mip,
            mip_count,
            base_layer: slice.base_layer,
            layer_count: slice.layer_count,
        })
    }

    fn index(&self, mip: u32, layer: u32) -> usize {
        (mip * self.desc.layers + layer) as usize
    }

    /// The tracked layout of one subresource (`UNDEFINED` for one the
    /// image does not have).
    pub(crate) fn layout_of(&self, mip: u32, layer: u32) -> vk::ImageLayout {
        self.layouts
            .get(self.index(mip, layer))
            .map_or(vk::ImageLayout::UNDEFINED, Cell::get)
    }

    /// Set the tracked layout of the subresource at `index`.
    pub(crate) fn set_layout_at(&self, index: usize, layout: vk::ImageLayout) {
        if let Some(cell) = self.layouts.get(index) {
            cell.set(layout);
            if self.layouts.len() == 1 {
                self.every.set(Some(layout));
            } else if self.every.get() != Some(layout) {
                self.every.set(None);
            }
        }
    }

    /// Set the tracked layout of every subresource.
    pub(crate) fn set_all_layouts(&self, layout: vk::ImageLayout) {
        for cell in &self.layouts {
            cell.set(layout);
        }
        self.every.set(Some(layout));
    }

    /// Whether `range` covers every subresource of the image.
    fn covers_all(&self, range: SubRange) -> bool {
        range.base_mip == 0
            && range.base_layer == 0
            && range.mip_count == self.desc.mip_levels
            && range.layer_count == self.desc.layers
    }

    /// The one layout every subresource of `range` is in, `None` when
    /// they differ. Answered from the summary without a walk when the
    /// whole image is known to be in one layout.
    fn uniform_layout(&self, range: SubRange) -> Option<vk::ImageLayout> {
        if let Some(every) = self.every.get() {
            return Some(every);
        }
        let first = self.layout_of(range.base_mip, range.base_layer);
        let same = (range.base_mip..range.base_mip + range.mip_count).all(|mip| {
            (range.base_layer..range.base_layer + range.layer_count)
                .all(|layer| self.layout_of(mip, layer) == first)
        });
        if same && self.covers_all(range) {
            // Learned from a full walk: later calls take the fast path.
            self.every.set(Some(first));
        }
        same.then_some(first)
    }

    /// Whether anything was ever written or rendered into some
    /// subresource of `range`.
    pub(crate) fn any_defined(&self, range: SubRange) -> bool {
        if let Some(every) = self.every.get() {
            return every != vk::ImageLayout::UNDEFINED;
        }
        (range.base_mip..range.base_mip + range.mip_count).any(|mip| {
            (range.base_layer..range.base_layer + range.layer_count)
                .any(|layer| self.layout_of(mip, layer) != vk::ImageLayout::UNDEFINED)
        })
    }

    /// The Vulkan range of `range`, over every aspect.
    pub(crate) fn vk_range(&self, range: SubRange) -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default()
            .aspect_mask(self.aspect())
            .base_mip_level(range.base_mip)
            .level_count(range.mip_count)
            .base_array_layer(range.base_layer)
            .layer_count(range.layer_count)
    }

    /// A barrier over `range` from `old` to `new`, leaving the tracked
    /// layouts alone.
    pub(crate) fn barrier(
        &self,
        range: SubRange,
        old: vk::ImageLayout,
        new: vk::ImageLayout,
    ) -> vk::ImageMemoryBarrier2<'static> {
        let (src_stage, src_access) = layout_masks(old);
        let (dst_stage, dst_access) = layout_masks(new);
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst_access)
            .old_layout(old)
            .new_layout(new)
            .image(self.image)
            .subresource_range(self.vk_range(range))
    }

    /// Queue the barriers that move every subresource of `range` to
    /// `new`, and update the tracked layouts. Each change is reported to
    /// `journal` as (subresource index, previous layout), so a caller
    /// whose commands never reach the queue can put them back.
    ///
    /// One barrier when the range is in one layout (the usual case); one
    /// per subresource that has to move otherwise.
    pub(crate) fn transition(
        &self,
        range: SubRange,
        new: vk::ImageLayout,
        barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
        journal: &mut dyn FnMut(usize, vk::ImageLayout),
    ) {
        let mips = range.base_mip..range.base_mip + range.mip_count;
        let layers = range.base_layer..range.base_layer + range.layer_count;
        let uniform = self.uniform_layout(range);
        if uniform == Some(new) {
            return;
        }
        if let Some(first) = uniform {
            barriers.push(self.barrier(range, first, new));
        }
        let uniform = uniform.is_some();
        for mip in mips {
            for layer in layers.clone() {
                let old = self.layout_of(mip, layer);
                if old == new {
                    continue;
                }
                if !uniform {
                    barriers.push(self.barrier(Self::one(mip, layer), old, new));
                }
                let index = self.index(mip, layer);
                journal(index, old);
                self.set_layout_at(index, new);
            }
        }
        if self.covers_all(range) {
            self.every.set(Some(new));
        }
    }
}

impl Drop for ImageInner {
    fn drop(&mut self) {
        // SAFETY: category 2 (ash dispatch): device live via the spine
        // `Rc`; every handle was created with these callbacks (null
        // handles, left by a creation that failed part-way, are legal to
        // destroy). No submit still references the image: a frame retains
        // this inner until its work provably ended, and the transfer lane
        // waits for each of its submissions.
        unsafe {
            let device = &self.shared.device;
            let callbacks = self.shared.alloc_cbs();
            for &view in &self.attachment_views {
                device.destroy_image_view(view, Some(&callbacks));
            }
            device.destroy_image_view(self.view, Some(&callbacks));
            device.destroy_image(self.image, Some(&callbacks));
            device.free_memory(self.memory, Some(&callbacks));
        }
    }
}

/// A GPU image: a texture, a render target, or both. Cloning shares the
/// same image.
#[derive(Clone)]
pub struct Image {
    pub(crate) inner: Rc<ImageInner>,
}

impl Image {
    /// The description the image was created from, with its mip count
    /// resolved.
    #[must_use]
    pub fn desc(&self) -> ImageDesc {
        self.inner.desc
    }

    /// What each texel stores.
    #[must_use]
    pub fn format(&self) -> Format {
        self.inner.desc.format
    }

    /// Width and height of mip level zero.
    #[must_use]
    pub fn extent(&self) -> Extent {
        self.inner.desc.extent
    }

    /// The number of mip levels.
    #[must_use]
    pub fn mip_levels(&self) -> u32 {
        self.inner.desc.mip_levels
    }

    /// The number of layers (six for a cube).
    #[must_use]
    pub fn layers(&self) -> u32 {
        self.inner.desc.layers
    }

    /// Samples per texel.
    #[must_use]
    pub fn samples(&self) -> u32 {
        self.inner.desc.samples
    }

    /// Width and height of one mip level.
    #[must_use]
    pub fn mip_extent(&self, level: u32) -> Extent {
        self.inner.mip_extent(level)
    }
}

impl core::fmt::Debug for Image {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Image")
            .field("desc", &self.inner.desc)
            .finish_non_exhaustive()
    }
}

/// Check a description against the adapter and resolve its mip count.
fn check_desc(
    shared: &DeviceShared,
    desc: &ImageDesc,
) -> Result<(ImageDesc, vk::Format), TargetError> {
    let unsupported = |what: &'static str| TargetError::Unsupported { what };
    let limits = &shared.caps.limits;
    let Extent { width, height } = desc.extent;
    if width == 0
        || height == 0
        || width > limits.max_image_dimension
        || height > limits.max_image_dimension
    {
        return Err(unsupported(
            "image extent is zero or past the adapter's limit",
        ));
    }
    let mut resolved = *desc;
    match desc.kind {
        ImageKind::D2 => {
            resolved.layers = 1;
            resolved.depth = 1;
        }
        ImageKind::Cube => {
            if width != height {
                return Err(unsupported("cube faces must be square"));
            }
            if width > shared.caps.max_image_dimension_cube {
                return Err(unsupported("cube face past the adapter's cube limit"));
            }
            resolved.layers = 6;
            resolved.depth = 1;
        }
        ImageKind::Array => {
            resolved.layers = desc.layers.max(1);
            resolved.depth = 1;
            if resolved.layers > shared.caps.max_array_layers {
                return Err(unsupported("more array layers than the adapter allows"));
            }
        }
        ImageKind::D3 => {
            resolved.layers = 1;
            resolved.depth = desc.depth.max(1);
            let limit = shared.caps.max_image_dimension_3d;
            if resolved.depth > limit || width > limit || height > limit {
                return Err(unsupported("3D image past the adapter's 3D limit"));
            }
            if desc.render_target {
                return Err(unsupported("3D images are not render targets"));
            }
        }
    }
    resolved.mip_levels = desc
        .mip_levels
        .clamp(1, full_mip_count(width, height, resolved.depth));
    match desc.samples {
        1 => {}
        4 => {
            if !desc.render_target || resolved.mip_levels != 1 || desc.kind != ImageKind::D2 {
                return Err(unsupported(
                    "a multisampled image is a 2D render target with one mip level",
                ));
            }
            if !limits.msaa4 {
                return Err(unsupported("4x multisampling"));
            }
        }
        _ => return Err(unsupported("sample counts other than 1 and 4")),
    }
    if desc.format.is_compressed() && !(width.is_multiple_of(4) && height.is_multiple_of(4)) {
        return Err(unsupported(
            "block-compressed images need a width and height that are multiples of four",
        ));
    }
    let vk_format = format_features(shared, desc.format, desc.render_target, desc.samples).ok_or(
        TargetError::FormatUnsupported {
            format: desc.format.name(),
        },
    )?;
    Ok((resolved, vk_format))
}

impl Device {
    /// Create an image. Its contents are undefined until written
    /// ([`Image::write`]) or rendered into.
    ///
    /// # Errors
    ///
    /// [`TargetError::FormatUnsupported`] when the adapter cannot create
    /// the format for this use, [`TargetError::Unsupported`] for a shape
    /// outside its limits, creation and memory errors from the driver,
    /// and [`TargetError::DeviceLost`] on a poisoned device.
    #[expect(
        clippy::too_many_lines,
        reason = "one linear bring-up ladder: image, memory, the sampling view, the attachment views"
    )]
    pub fn create_image(&self, desc: &ImageDesc) -> Result<Image, TargetError> {
        let shared = &self.shared;
        if shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        let (desc, vk_format) = check_desc(shared, desc)?;
        let depth_format = desc.format.is_depth();
        let multisampled = desc.samples > 1;
        let mut usage = vk::ImageUsageFlags::TRANSFER_SRC;
        if !multisampled {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        if !depth_format && !multisampled {
            usage |= vk::ImageUsageFlags::TRANSFER_DST;
        }
        if desc.render_target {
            usage |= if depth_format {
                vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
            } else {
                vk::ImageUsageFlags::COLOR_ATTACHMENT
            };
        }
        let info = vk::ImageCreateInfo::default()
            .flags(if desc.kind == ImageKind::Cube {
                vk::ImageCreateFlags::CUBE_COMPATIBLE
            } else {
                vk::ImageCreateFlags::empty()
            })
            .image_type(if desc.kind == ImageKind::D3 {
                vk::ImageType::TYPE_3D
            } else {
                vk::ImageType::TYPE_2D
            })
            .format(vk_format)
            .extent(vk::Extent3D {
                width: desc.extent.width,
                height: desc.extent.height,
                depth: desc.depth,
            })
            .mip_levels(desc.mip_levels)
            .array_layers(desc.layers)
            .samples(if multisampled {
                vk::SampleCountFlags::TYPE_4
            } else {
                vk::SampleCountFlags::TYPE_1
            })
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let device = &shared.device;
        // The adapter's verdict on this exact combination of format,
        // type, usage and flags — narrower than its general limits.
        // SAFETY: category 2 (ash dispatch): instance and physical device
        // live via the spine; the query fills caller-owned structs.
        let (offered, features) = unsafe {
            (
                shared.instance.get_physical_device_image_format_properties(
                    shared.physical,
                    vk_format,
                    info.image_type,
                    info.tiling,
                    info.usage,
                    info.flags,
                ),
                shared
                    .instance
                    .get_physical_device_format_properties(shared.physical, vk_format)
                    .optimal_tiling_features,
            )
        };
        let offered = offered.map_err(|_| TargetError::FormatUnsupported {
            format: desc.format.name(),
        })?;
        if desc.extent.width > offered.max_extent.width
            || desc.extent.height > offered.max_extent.height
            || desc.depth > offered.max_extent.depth
            || desc.mip_levels > offered.max_mip_levels
            || desc.layers > offered.max_array_layers
            || !offered.sample_counts.contains(info.samples)
        {
            return Err(TargetError::Unsupported {
                what: "the adapter does not offer this format at this size, mip count, layer count or sample count",
            });
        }
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the image.
        let image = unsafe { device.create_image(&info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateImage", code))?;
        // From here the inner owns what exists: dropping it on an early
        // return destroys exactly what was created (null handles are
        // legal to destroy).
        let mut inner = ImageInner {
            shared: Rc::clone(shared),
            image,
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            attachment_views: Vec::new(),
            desc,
            vk_format,
            linear_filterable: features
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
            layouts: (0..desc.mip_levels * desc.layers)
                .map(|_| Cell::new(vk::ImageLayout::UNDEFINED))
                .collect(),
            every: Cell::new(Some(vk::ImageLayout::UNDEFINED)),
            frame_stamp: Cell::new(0),
            attached: Cell::new(0),
            touched: Cell::new(0),
            queued: Cell::new(false),
        };
        // SAFETY: image live; instance and physical device live.
        let (requirements, memory_properties) = unsafe {
            (
                device.get_image_memory_requirements(image),
                shared
                    .instance
                    .get_physical_device_memory_properties(shared.physical),
            )
        };
        let memory_type = image_memory_type(&memory_properties, requirements.memory_type_bits)
            .ok_or_else(|| no_memory_type("image memory type"))?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: device live; info local.
        inner.memory = unsafe { device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkAllocateMemory(image)", code))?;
        // SAFETY: image and memory live; offset 0 within an allocation
        // sized from this image's own requirements.
        unsafe { device.bind_image_memory(image, inner.memory, 0) }
            .map_err(|code| creation("vkBindImageMemory", code))?;

        let sample_aspect = if depth_format {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        };
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(match desc.kind {
                ImageKind::D2 => vk::ImageViewType::TYPE_2D,
                ImageKind::Cube => vk::ImageViewType::CUBE,
                ImageKind::Array => vk::ImageViewType::TYPE_2D_ARRAY,
                ImageKind::D3 => vk::ImageViewType::TYPE_3D,
            })
            .format(vk_format)
            .subresource_range(inner.full_range().aspect_mask(sample_aspect));
        // SAFETY: image live and bound; info local.
        inner.view = unsafe { device.create_image_view(&view_info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateImageView", code))?;

        if desc.render_target {
            inner
                .attachment_views
                .reserve_exact((desc.mip_levels * desc.layers) as usize);
            for mip in 0..desc.mip_levels {
                for layer in 0..desc.layers {
                    let info = vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk_format)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(inner.aspect())
                                .base_mip_level(mip)
                                .level_count(1)
                                .base_array_layer(layer)
                                .layer_count(1),
                        );
                    // SAFETY: image live and bound; info local.
                    let view =
                        unsafe { device.create_image_view(&info, Some(&shared.alloc_cbs())) }
                            .map_err(|code| creation("vkCreateImageView(attachment)", code))?;
                    inner.attachment_views.push(view);
                }
            }
        }
        Ok(Image {
            inner: Rc::new(inner),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::full_mip_count;

    #[test]
    fn the_full_chain_ends_at_one_texel() {
        assert_eq!(full_mip_count(1, 1, 1), 1);
        assert_eq!(full_mip_count(2, 1, 1), 2);
        assert_eq!(full_mip_count(256, 256, 1), 9);
        assert_eq!(full_mip_count(300, 200, 1), 9);
        assert_eq!(full_mip_count(33, 33, 33), 6);
    }
}
