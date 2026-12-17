//! Bind groups: several resources behind one descriptor set.
//!
//! A [`BindGroupLayout`] declares what a set holds — sampled images,
//! uniform blocks, read-only storage buffers — and which shader stages
//! see each entry. A [`BindGroup`] is one written instance of a layout,
//! immutable after creation and holding shared ownership of everything it
//! points at. A pipeline names up to [`MAX_BIND_GROUPS`] layouts; a draw
//! binds one group per declared set.

use core::cell::Cell;
use std::rc::Rc;

use ash::vk;

use crate::error::PipelineError;
use crate::vk::buffer::{Buffer, BufferInner, MAX_FRAME_SLOTS};
use crate::vk::device::{Device, DeviceShared};
use crate::vk::image::{Image, ImageInner, ImageKind, ImageSlice, SubRange};
use crate::vk::pipeline::{Sampler, SamplerInner, creation};
use crate::vk::static_buffer::StaticBuffer;
use crate::vk::texture::{Texture, TextureInner};

/// How many bind groups (descriptor sets) one pipeline may declare.
pub const MAX_BIND_GROUPS: usize = 4;

/// How many entries one bind group may hold.
pub const MAX_BIND_ENTRIES: usize = 32;

/// Binding numbers are below this: a set's storage grows with its
/// largest binding number, so an arbitrary one is not handed to the
/// driver.
pub const MAX_BINDING_NUMBER: u32 = 256;

/// How many per-draw offsets one draw may carry across all of its bind
/// groups.
pub const MAX_DYNAMIC_OFFSETS: usize = 4;

/// The shader stages an entry is visible to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stages(u8);

impl Stages {
    /// The vertex stage only.
    pub const VERTEX: Self = Self(1);
    /// The fragment stage only.
    pub const FRAGMENT: Self = Self(2);
    /// Both stages.
    pub const BOTH: Self = Self(3);

    /// Whether the vertex stage is included.
    pub(crate) const fn vertex(self) -> bool {
        self.0 & 1 != 0
    }

    /// Whether the fragment stage is included.
    pub(crate) const fn fragment(self) -> bool {
        self.0 & 2 != 0
    }

    fn to_vk(self) -> vk::ShaderStageFlags {
        let mut flags = vk::ShaderStageFlags::empty();
        if self.0 & 1 != 0 {
            flags |= vk::ShaderStageFlags::VERTEX;
        }
        if self.0 & 2 != 0 {
            flags |= vk::ShaderStageFlags::FRAGMENT;
        }
        flags
    }
}

/// What one entry of a bind group is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BindKind {
    /// An image with its sampler (`sampler2D`, `samplerCube`,
    /// `sampler2DArray`, `sampler3D`, `sampler2DShadow`).
    SampledImage,
    /// A std140 uniform block at a fixed place in a per-frame buffer.
    UniformBlock,
    /// A uniform block whose place in its buffer each draw chooses, by a
    /// byte offset added to the entry's base.
    UniformBlockDynamic,
    /// A read-only storage buffer (`readonly buffer`, std430).
    StorageBuffer,
}

impl BindKind {
    fn to_vk(self) -> vk::DescriptorType {
        match self {
            Self::SampledImage => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            Self::UniformBlock => vk::DescriptorType::UNIFORM_BUFFER,
            Self::UniformBlockDynamic => vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
            Self::StorageBuffer => vk::DescriptorType::STORAGE_BUFFER,
        }
    }
}

/// One declared entry of a [`BindGroupLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutEntry {
    /// The binding number the shader names (`binding = N`).
    pub binding: u32,
    /// What the entry is.
    pub kind: BindKind,
    /// Which stages read it.
    pub stages: Stages,
}

impl LayoutEntry {
    /// A sampled image at `binding`.
    #[must_use]
    pub const fn sampled(binding: u32, stages: Stages) -> Self {
        Self {
            binding,
            kind: BindKind::SampledImage,
            stages,
        }
    }

    /// A uniform block at `binding`.
    #[must_use]
    pub const fn uniform(binding: u32, stages: Stages) -> Self {
        Self {
            binding,
            kind: BindKind::UniformBlock,
            stages,
        }
    }

    /// A uniform block at `binding` whose offset each draw supplies.
    #[must_use]
    pub const fn uniform_dynamic(binding: u32, stages: Stages) -> Self {
        Self {
            binding,
            kind: BindKind::UniformBlockDynamic,
            stages,
        }
    }

    /// A read-only storage buffer at `binding`.
    #[must_use]
    pub const fn storage(binding: u32, stages: Stages) -> Self {
        Self {
            binding,
            kind: BindKind::StorageBuffer,
            stages,
        }
    }
}

pub(crate) struct BindGroupLayoutInner {
    shared: Rc<DeviceShared>,
    pub(crate) layout: vk::DescriptorSetLayout,
    /// The declared entries, sorted by binding number.
    pub(crate) entries: Vec<LayoutEntry>,
    /// How many entries take a per-draw offset.
    pub(crate) dynamic_count: u32,
}

impl Drop for BindGroupLayoutInner {
    fn drop(&mut self) {
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the layout was created with these callbacks. Pipelines and
        // groups built from it hold this inner, so nothing that needs the
        // layout outlives it.
        unsafe {
            self.shared
                .device
                .destroy_descriptor_set_layout(self.layout, Some(&self.shared.alloc_cbs()));
        }
    }
}

/// The declared shape of a bind group. Cloning shares the same layout.
#[derive(Clone)]
pub struct BindGroupLayout {
    pub(crate) inner: Rc<BindGroupLayoutInner>,
}

impl BindGroupLayout {
    /// The declared entries, sorted by binding number.
    #[must_use]
    pub fn entries(&self) -> &[LayoutEntry] {
        &self.inner.entries
    }
}

impl core::fmt::Debug for BindGroupLayout {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BindGroupLayout")
            .field("entries", &self.inner.entries)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Image(&'a Image, Option<ImageSlice>, &'a Sampler),
    Texture(&'a Texture, &'a Sampler),
    Uniform(&'a Rc<BufferInner>, usize, usize),
    Storage(&'a Rc<BufferInner>, usize, usize),
}

/// What one binding number of a [`BindGroup`] points at.
#[derive(Clone, Copy)]
pub struct BindEntry<'a> {
    binding: u32,
    source: Source<'a>,
}

impl<'a> BindEntry<'a> {
    /// `image` read through `sampler`. Multisampled images cannot be
    /// sampled.
    #[must_use]
    pub fn image(binding: u32, image: &'a Image, sampler: &'a Sampler) -> Self {
        Self {
            binding,
            source: Source::Image(image, None, sampler),
        }
    }

    /// Part of `image` — a run of its layers and mip levels — read
    /// through `sampler`. A single layer is sampled as a plain 2D image,
    /// whatever the image's own kind.
    #[must_use]
    pub fn image_slice(
        binding: u32,
        image: &'a Image,
        slice: ImageSlice,
        sampler: &'a Sampler,
    ) -> Self {
        Self {
            binding,
            source: Source::Image(image, Some(slice), sampler),
        }
    }

    /// A [`Texture`] read through `sampler`.
    #[must_use]
    pub fn texture(binding: u32, texture: &'a Texture, sampler: &'a Sampler) -> Self {
        Self {
            binding,
            source: Source::Texture(texture, sampler),
        }
    }

    /// `bytes` bytes of a per-frame buffer, starting at `offset`, as a
    /// uniform block. `offset` is a multiple of
    /// [`Limits::uniform_offset_alignment`](crate::Limits::uniform_offset_alignment)
    /// and `bytes` at most
    /// [`Limits::max_uniform_block_bytes`](crate::Limits::max_uniform_block_bytes).
    #[must_use]
    pub fn uniform(binding: u32, buffer: &'a Buffer, offset: usize, bytes: usize) -> Self {
        Self {
            binding,
            source: Source::Uniform(&buffer.inner, offset, bytes),
        }
    }

    /// `bytes` bytes of a [`StaticBuffer`], starting at `offset`, as a
    /// uniform block, under the same offset and size rules as
    /// [`uniform`](Self::uniform).
    #[must_use]
    pub fn uniform_static(
        binding: u32,
        buffer: &'a StaticBuffer,
        offset: usize,
        bytes: usize,
    ) -> Self {
        Self {
            binding,
            source: Source::Uniform(&buffer.inner, offset, bytes),
        }
    }

    /// `bytes` bytes of a per-frame buffer, starting at `offset`, as a
    /// read-only storage buffer. `offset` is a multiple of
    /// [`Limits::storage_offset_alignment`](crate::Limits::storage_offset_alignment).
    #[must_use]
    pub fn storage(binding: u32, buffer: &'a Buffer, offset: usize, bytes: usize) -> Self {
        Self {
            binding,
            source: Source::Storage(&buffer.inner, offset, bytes),
        }
    }

    /// `bytes` bytes of a [`StaticBuffer`], starting at `offset`, as a
    /// read-only storage buffer, under the same offset rule as
    /// [`storage`](Self::storage).
    #[must_use]
    pub fn storage_static(
        binding: u32,
        buffer: &'a StaticBuffer,
        offset: usize,
        bytes: usize,
    ) -> Self {
        Self {
            binding,
            source: Source::Storage(&buffer.inner, offset, bytes),
        }
    }
}

impl core::fmt::Debug for BindEntry<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let kind = match self.source {
            Source::Image(..) => "image",
            Source::Texture(..) => "texture",
            Source::Uniform(..) => "uniform",
            Source::Storage(..) => "storage",
        };
        f.debug_struct("BindEntry")
            .field("binding", &self.binding)
            .field("kind", &kind)
            .finish()
    }
}

/// What a group keeps alive besides its images and buffers.
enum Hold {
    Sampler(#[allow(dead_code)] Rc<SamplerInner>),
    Texture(#[allow(dead_code)] Rc<TextureInner>),
}

pub(crate) struct BindGroupInner {
    pub(crate) shared: Rc<DeviceShared>,
    pool: vk::DescriptorPool,
    /// One written set per frame slot when the group reads per-frame
    /// buffers (each set points at its slot's region); otherwise — only
    /// images and static buffers — one set repeated.
    pub(crate) sets: [vk::DescriptorSet; MAX_FRAME_SLOTS],
    pub(crate) layout: Rc<BindGroupLayoutInner>,
    /// Every image the group samples, for the pass's layout walk.
    pub(crate) images: Vec<(Rc<ImageInner>, SubRange)>,
    /// Every per-frame buffer the group reads, for the one-target rule.
    pub(crate) buffers: Vec<Rc<BufferInner>>,
    /// Samplers and textures, held only so they outlive the sets.
    holds: Vec<Hold>,
    /// The views created for image slices, by binding number; destroyed
    /// with the group.
    views: Vec<(u32, vk::ImageView)>,
    /// The last frame that retained this group.
    pub(crate) frame_stamp: Cell<u64>,
    /// The last pass that walked this group's images.
    pub(crate) pass_stamp: Cell<u64>,
    /// The last pass whose frame check walked this group.
    pub(crate) check_stamp: Cell<u64>,
    /// For each entry that takes a per-draw offset, in binding order:
    /// the largest offset that keeps its block inside its buffer.
    pub(crate) dynamic_room: Vec<u32>,
}

impl Drop for BindGroupInner {
    fn drop(&mut self) {
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the pool and the slice views were created with these callbacks,
        // and destroying the pool frees its sets. No submit still reads
        // them: a frame retains this inner until its work provably ended.
        // The images the views look at are still alive — `images` drops
        // after this body.
        unsafe {
            self.shared
                .device
                .destroy_descriptor_pool(self.pool, Some(&self.shared.alloc_cbs()));
            for &(_, view) in &self.views {
                self.shared
                    .device
                    .destroy_image_view(view, Some(&self.shared.alloc_cbs()));
            }
        }
    }
}

/// One written instance of a [`BindGroupLayout`]. Cloning shares the
/// same group.
#[derive(Clone)]
pub struct BindGroup {
    pub(crate) inner: Rc<BindGroupInner>,
}

impl core::fmt::Debug for BindGroup {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BindGroup")
            .field("entries", &self.inner.layout.entries.len())
            .finish_non_exhaustive()
    }
}

/// Check a layout declaration; the message names the first problem.
fn check_layout(entries: &[LayoutEntry]) -> Result<(), &'static str> {
    if entries.is_empty() {
        return Err("a bind group layout needs at least one entry");
    }
    if entries.len() > MAX_BIND_ENTRIES {
        return Err("a bind group layout holds at most MAX_BIND_ENTRIES entries");
    }
    for (index, entry) in entries.iter().enumerate() {
        if entry.binding >= MAX_BINDING_NUMBER {
            return Err("a bind group entry's binding number is below MAX_BINDING_NUMBER");
        }
        if entry.stages.0 == 0 {
            return Err("a bind group entry must be visible to at least one stage");
        }
        if entries[..index]
            .iter()
            .any(|other| other.binding == entry.binding)
        {
            return Err("two bind group entries share a binding number");
        }
    }
    Ok(())
}

/// Check a group's entries against its layout and the adapter's limits;
/// the message names the first problem.
fn check_group(
    shared: &Rc<DeviceShared>,
    layout: &BindGroupLayoutInner,
    entries: &[BindEntry<'_>],
) -> Result<(), &'static str> {
    if entries.len() != layout.entries.len() {
        return Err("a bind group supplies exactly one entry per layout entry");
    }
    let limits = &shared.caps.limits;
    for declared in &layout.entries {
        let mut matches = entries
            .iter()
            .filter(|entry| entry.binding == declared.binding);
        let (Some(entry), None) = (matches.next(), matches.next()) else {
            return Err("a bind group supplies exactly one entry per declared binding number");
        };
        match (declared.kind, entry.source) {
            (BindKind::SampledImage, Source::Image(image, slice, sampler)) => {
                if !Rc::ptr_eq(&image.inner.shared, shared)
                    || !Rc::ptr_eq(&sampler.inner.shared, shared)
                {
                    return Err("a bind group entry comes from a different device");
                }
                let desc = &image.inner.desc;
                if desc.samples != 1 {
                    return Err("a multisampled image cannot be sampled; resolve it first");
                }
                if let Some(slice) = slice
                    && image.inner.resolve(slice).is_none()
                {
                    return Err(
                        "an image slice names mip levels or layers the image does not have",
                    );
                }
                if sampler.inner.linear && !image.inner.linear_filterable {
                    return Err(
                        "this adapter cannot filter the image's format linearly; sample it through a nearest sampler",
                    );
                }
            }
            (BindKind::SampledImage, Source::Texture(texture, sampler)) => {
                if !Rc::ptr_eq(texture.shared(), shared)
                    || !Rc::ptr_eq(&sampler.inner.shared, shared)
                {
                    return Err("a bind group entry comes from a different device");
                }
            }
            (
                BindKind::UniformBlock | BindKind::UniformBlockDynamic,
                Source::Uniform(buffer, offset, bytes),
            ) => {
                if !Rc::ptr_eq(&buffer.shared, shared) {
                    return Err("a bind group entry comes from a different device");
                }
                if bytes == 0
                    || offset
                        .checked_add(bytes)
                        .is_none_or(|end| end > buffer.capacity)
                {
                    return Err("a uniform entry reaches past its buffer's per-frame capacity");
                }
                if bytes > limits.max_uniform_block_bytes as usize {
                    return Err("a uniform entry is larger than Limits::max_uniform_block_bytes");
                }
                if offset % limits.uniform_offset_alignment as usize != 0 {
                    return Err(
                        "a uniform entry's offset is not a multiple of Limits::uniform_offset_alignment",
                    );
                }
            }
            (BindKind::StorageBuffer, Source::Storage(buffer, offset, bytes)) => {
                if !Rc::ptr_eq(&buffer.shared, shared) {
                    return Err("a bind group entry comes from a different device");
                }
                if bytes == 0
                    || offset
                        .checked_add(bytes)
                        .is_none_or(|end| end > buffer.capacity)
                {
                    return Err("a storage entry reaches past its buffer's per-frame capacity");
                }
                if offset % limits.storage_offset_alignment as usize != 0 {
                    return Err(
                        "a storage entry's offset is not a multiple of Limits::storage_offset_alignment",
                    );
                }
            }
            _ => return Err("a bind group entry is of a different kind than its layout declares"),
        }
    }
    Ok(())
}

impl Device {
    /// Declare the shape of a bind group: up to [`MAX_BIND_ENTRIES`]
    /// entries with distinct binding numbers.
    ///
    /// # Errors
    ///
    /// [`PipelineError::Unsupported`] for a malformed declaration,
    /// creation errors from the driver.
    pub fn create_bind_group_layout(
        &self,
        entries: &[LayoutEntry],
    ) -> Result<BindGroupLayout, PipelineError> {
        check_layout(entries).map_err(|what| PipelineError::Unsupported { what })?;
        let mut sorted = entries.to_vec();
        sorted.sort_by_key(|entry| entry.binding);
        let mut bindings = [vk::DescriptorSetLayoutBinding::default(); MAX_BIND_ENTRIES];
        for (slot, entry) in bindings.iter_mut().zip(&sorted) {
            *slot = vk::DescriptorSetLayoutBinding::default()
                .binding(entry.binding)
                .descriptor_type(entry.kind.to_vk())
                .descriptor_count(1)
                .stage_flags(entry.stages.to_vk());
        }
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings[..sorted.len()]);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info and the array it points at are locals.
        let layout = unsafe {
            self.shared
                .device
                .create_descriptor_set_layout(&info, Some(&self.shared.alloc_cbs()))
        }
        .map_err(|code| creation("vkCreateDescriptorSetLayout", code))?;
        let dynamic_count = sorted
            .iter()
            .filter(|entry| entry.kind == BindKind::UniformBlockDynamic)
            .count();
        Ok(BindGroupLayout {
            inner: Rc::new(BindGroupLayoutInner {
                shared: Rc::clone(&self.shared),
                layout,
                entries: sorted,
                dynamic_count: u32::try_from(dynamic_count).unwrap_or(u32::MAX),
            }),
        })
    }

    /// Write one instance of `layout`: exactly one entry per declared
    /// binding number, of the declared kind.
    ///
    /// The group holds shared ownership of every image, texture, sampler
    /// and buffer it names, and is immutable: to point somewhere else,
    /// create another group.
    ///
    /// # Errors
    ///
    /// [`PipelineError::Unsupported`] when the entries do not match the
    /// layout or the adapter's limits, creation errors from the driver.
    #[expect(
        clippy::too_many_lines,
        reason = "one linear build: pool, sets, then one write per entry per slot"
    )]
    pub fn create_bind_group(
        &self,
        layout: &BindGroupLayout,
        entries: &[BindEntry<'_>],
    ) -> Result<BindGroup, PipelineError> {
        let shared = &self.shared;
        check_group(shared, &layout.inner, entries)
            .map_err(|what| PipelineError::Unsupported { what })?;

        let per_slot = entries.iter().any(|entry| match entry.source {
            Source::Uniform(buffer, ..) | Source::Storage(buffer, ..) => buffer.slot_stride != 0,
            _ => false,
        });
        let set_count = if per_slot { MAX_FRAME_SLOTS } else { 1 };
        let mut sizes = [vk::DescriptorPoolSize::default(); 4];
        let mut size_count = 0usize;
        for kind in [
            BindKind::SampledImage,
            BindKind::UniformBlock,
            BindKind::UniformBlockDynamic,
            BindKind::StorageBuffer,
        ] {
            let count = layout
                .inner
                .entries
                .iter()
                .filter(|entry| entry.kind == kind)
                .count();
            if count > 0 {
                sizes[size_count] = vk::DescriptorPoolSize::default()
                    .ty(kind.to_vk())
                    .descriptor_count(u32::try_from(count * set_count).unwrap_or(u32::MAX));
                size_count += 1;
            }
        }
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(u32::try_from(set_count).unwrap_or(1))
            .pool_sizes(&sizes[..size_count]);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info and its array are locals.
        let pool = unsafe {
            shared
                .device
                .create_descriptor_pool(&pool_info, Some(&shared.alloc_cbs()))
        }
        .map_err(|code| creation("vkCreateDescriptorPool", code))?;
        // From here the inner owns the pool, so every early return below
        // destroys it.
        let mut inner = BindGroupInner {
            shared: Rc::clone(shared),
            pool,
            sets: [vk::DescriptorSet::null(); MAX_FRAME_SLOTS],
            layout: Rc::clone(&layout.inner),
            images: Vec::new(),
            buffers: Vec::new(),
            holds: Vec::new(),
            views: Vec::new(),
            frame_stamp: Cell::new(0),
            pass_stamp: Cell::new(0),
            check_stamp: Cell::new(0),
            dynamic_room: Vec::new(),
        };
        for declared in &layout.inner.entries {
            if declared.kind != BindKind::UniformBlockDynamic {
                continue;
            }
            let room = entries
                .iter()
                .find(|entry| entry.binding == declared.binding)
                .and_then(|entry| match entry.source {
                    Source::Uniform(buffer, offset, bytes) => {
                        buffer.capacity.checked_sub(offset + bytes)
                    }
                    _ => None,
                })
                .unwrap_or(0);
            inner
                .dynamic_room
                .push(u32::try_from(room).unwrap_or(u32::MAX));
        }
        let set_layouts = [layout.inner.layout; MAX_FRAME_SLOTS];
        let alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&set_layouts[..set_count]);
        // SAFETY: pool and layout live; the info is a local.
        let sets = unsafe { shared.device.allocate_descriptor_sets(&alloc) }
            .map_err(|code| creation("vkAllocateDescriptorSets", code))?;
        for (slot, set) in inner.sets.iter_mut().enumerate() {
            *set = sets
                .get(slot.min(set_count - 1))
                .copied()
                .unwrap_or_default();
        }

        for entry in entries {
            match entry.source {
                Source::Image(image, slice, sampler) => {
                    let range = slice
                        .and_then(|slice| image.inner.resolve(slice))
                        .unwrap_or_else(|| image.inner.whole());
                    inner.images.push((Rc::clone(&image.inner), range));
                    inner.holds.push(Hold::Sampler(Rc::clone(&sampler.inner)));
                    if let Some(slice) = slice {
                        // A view of its own, owned (and destroyed) by the
                        // group; the whole-image view otherwise.
                        let desc = &image.inner.desc;
                        let view_type = if desc.kind == ImageKind::D3 {
                            vk::ImageViewType::TYPE_3D
                        } else if slice.layer_count == 1 {
                            vk::ImageViewType::TYPE_2D
                        } else if desc.kind == ImageKind::Cube && slice.layer_count == 6 {
                            vk::ImageViewType::CUBE
                        } else {
                            vk::ImageViewType::TYPE_2D_ARRAY
                        };
                        let info = vk::ImageViewCreateInfo::default()
                            .image(image.inner.image)
                            .view_type(view_type)
                            .format(image.inner.vk_format)
                            .subresource_range(
                                vk::ImageSubresourceRange::default()
                                    .aspect_mask(if desc.format.is_depth() {
                                        vk::ImageAspectFlags::DEPTH
                                    } else {
                                        vk::ImageAspectFlags::COLOR
                                    })
                                    .base_mip_level(range.base_mip)
                                    .level_count(range.mip_count)
                                    .base_array_layer(range.base_layer)
                                    .layer_count(range.layer_count),
                            );
                        // SAFETY: category 2 (ash dispatch): device and
                        // image live (the group now holds the image); the
                        // range was checked against the image above; the
                        // info is a local.
                        let view = unsafe {
                            shared
                                .device
                                .create_image_view(&info, Some(&shared.alloc_cbs()))
                        }
                        .map_err(|code| creation("vkCreateImageView(slice)", code))?;
                        inner.views.push((entry.binding, view));
                    }
                }
                Source::Texture(texture, sampler) => {
                    inner.holds.push(Hold::Texture(Rc::clone(&texture.inner)));
                    inner.holds.push(Hold::Sampler(Rc::clone(&sampler.inner)));
                }
                Source::Uniform(buffer, ..) | Source::Storage(buffer, ..) => {
                    if !inner.buffers.iter().any(|held| Rc::ptr_eq(held, buffer)) {
                        inner.buffers.push(Rc::clone(buffer));
                    }
                }
            }
        }

        for (slot, &set) in inner.sets.iter().enumerate().take(set_count) {
            for entry in entries {
                let kind = layout
                    .inner
                    .entries
                    .iter()
                    .find(|declared| declared.binding == entry.binding)
                    .map_or(BindKind::SampledImage, |declared| declared.kind);
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(entry.binding)
                    .descriptor_type(kind.to_vk());
                match entry.source {
                    Source::Image(image, _, sampler) => {
                        let view = inner
                            .views
                            .iter()
                            .find(|(binding, _)| *binding == entry.binding)
                            .map_or(image.inner.view, |&(_, view)| view);
                        let info = [vk::DescriptorImageInfo::default()
                            .sampler(sampler.inner.sampler)
                            .image_view(view)
                            .image_layout(image.inner.sampled_layout())];
                        // SAFETY: set, view and sampler live (the group
                        // holds them); the write and its info are locals.
                        unsafe {
                            shared
                                .device
                                .update_descriptor_sets(&[write.image_info(&info)], &[]);
                        }
                    }
                    Source::Texture(texture, sampler) => {
                        let info = [vk::DescriptorImageInfo::default()
                            .sampler(sampler.inner.sampler)
                            .image_view(texture.inner.view)
                            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                        // SAFETY: as above.
                        unsafe {
                            shared
                                .device
                                .update_descriptor_sets(&[write.image_info(&info)], &[]);
                        }
                    }
                    Source::Uniform(buffer, offset, bytes)
                    | Source::Storage(buffer, offset, bytes) => {
                        let info = [vk::DescriptorBufferInfo::default()
                            .buffer(buffer.buffer)
                            .offset(slot as u64 * buffer.slot_stride + offset as u64)
                            .range(bytes as u64)];
                        // SAFETY: set and buffer live (the group holds
                        // them); the range lies inside this slot's region
                        // by `check_group`; the write and its info are
                        // locals.
                        unsafe {
                            shared
                                .device
                                .update_descriptor_sets(&[write.buffer_info(&info)], &[]);
                        }
                    }
                }
            }
        }
        Ok(BindGroup {
            inner: Rc::new(inner),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutEntry, MAX_BIND_ENTRIES, Stages, check_layout};

    #[test]
    fn a_layout_is_refused_for_its_first_problem() {
        assert!(check_layout(&[]).is_err());
        let twice = [
            LayoutEntry::sampled(1, Stages::FRAGMENT),
            LayoutEntry::uniform(1, Stages::BOTH),
        ];
        assert_eq!(
            check_layout(&twice),
            Err("two bind group entries share a binding number")
        );
        let many: Vec<LayoutEntry> = (0u32..)
            .take(MAX_BIND_ENTRIES + 1)
            .map(|binding| LayoutEntry::sampled(binding, Stages::FRAGMENT))
            .collect();
        assert!(check_layout(&many).is_err());
        assert!(check_layout(&many[..MAX_BIND_ENTRIES]).is_ok());
        // No public constant names an empty stage set, but the field is
        // a plain mask: an entry nothing can see is refused, not built.
        let unseen = [LayoutEntry {
            stages: Stages(0),
            ..LayoutEntry::sampled(0, Stages::FRAGMENT)
        }];
        assert_eq!(
            check_layout(&unseen),
            Err("a bind group entry must be visible to at least one stage")
        );
    }
}
