//! Moving texels between the host and an [`Image`](crate::Image):
//! uploads, partial updates, mip generation and readback.
//!
//! Synchronous calls record, submit and wait on the device's transfer
//! lane and land on the GPU in call order relative to frames. A deferred
//! upload is copied into a queue and recorded at the top of the next
//! frame instead. Images live in device-local memory; the bytes travel
//! through a staging buffer. Layouts are tracked per subresource, so an
//! upload moves only the levels and layers it writes.

use std::rc::{Rc, Weak};

use ash::vk;

use crate::error::TargetError;
use crate::vk::device::{Device, DeviceShared};
use crate::vk::image::{Image, ImageInner, ImageKind, SubRange};
use crate::vk::offscreen::creation;
use crate::vk::upload;

/// How many bytes may wait in the deferred-upload queue. A write that
/// would pass it applies the queue through the transfer lane first, so
/// the queue is bounded however long no frame is recorded.
pub(crate) const PENDING_UPLOAD_BUDGET: usize = 32 * 1024 * 1024;

/// A box of texels inside one mip level of one layer of an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageRegion {
    /// The mip level.
    pub mip: u32,
    /// The layer: an array layer, or a cube face in +X, -X, +Y, -Y, +Z,
    /// -Z order. Zero for 2D and 3D images.
    pub layer: u32,
    /// Left edge, in texels of the mip level.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// First depth slice (3D images; zero otherwise).
    pub z: u32,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Depth in slices (3D images; one otherwise).
    pub depth: u32,
}

impl ImageRegion {
    /// The whole of one mip level of one layer of `image`.
    #[must_use]
    pub fn level(image: &Image, mip: u32, layer: u32) -> Self {
        let extent = image.inner.mip_extent(mip);
        Self {
            mip,
            layer,
            x: 0,
            y: 0,
            z: 0,
            width: extent.width,
            height: extent.height,
            depth: image.inner.mip_depth(mip),
        }
    }

    /// A rectangle of one mip level of one layer of a 2D, cube or array
    /// image.
    #[must_use]
    pub const fn rect(mip: u32, layer: u32, x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            mip,
            layer,
            x,
            y,
            z: 0,
            width,
            height,
            depth: 1,
        }
    }

    /// The exclusive far corner, widened so the sums cannot wrap.
    fn end(&self) -> (u64, u64, u64) {
        (
            u64::from(self.x) + u64::from(self.width),
            u64::from(self.y) + u64::from(self.height),
            u64::from(self.z) + u64::from(self.depth),
        )
    }

    /// Whether the two regions share a texel of the same subresource.
    fn overlaps(&self, other: &Self) -> bool {
        let (ax, ay, az) = self.end();
        let (bx, by, bz) = other.end();
        self.mip == other.mip
            && self.layer == other.layer
            && u64::from(self.x) < bx
            && u64::from(other.x) < ax
            && u64::from(self.y) < by
            && u64::from(other.y) < ay
            && u64::from(self.z) < bz
            && u64::from(other.z) < az
    }

    /// Whether this region holds every texel of `other`.
    fn covers(&self, other: &Self) -> bool {
        let (ax, ay, az) = self.end();
        let (bx, by, bz) = other.end();
        self.mip == other.mip
            && self.layer == other.layer
            && self.x <= other.x
            && self.y <= other.y
            && self.z <= other.z
            && bx <= ax
            && by <= ay
            && bz <= az
    }
}

/// Image uploads waiting for the next recorded frame: their bytes back
/// to back, and where each one goes.
#[derive(Default)]
pub(crate) struct PendingUploads {
    pub(crate) bytes: Vec<u8>,
    pub(crate) items: Vec<PendingUpload>,
}

/// One queued upload. The image is held weakly: an image dropped before
/// its upload is applied simply is not uploaded to.
pub(crate) struct PendingUpload {
    pub(crate) image: Weak<ImageInner>,
    pub(crate) region: ImageRegion,
    /// Where the texels start in [`PendingUploads::bytes`]: a multiple
    /// of 16, so of every texel and block size.
    pub(crate) offset: usize,
    pub(crate) len: usize,
    /// Set when a later queued write covers this one entirely.
    pub(crate) dead: bool,
}

impl PendingUpload {
    /// The copy that applies this upload from a buffer holding the
    /// queue's bytes.
    pub(crate) fn copy(&self) -> vk::BufferImageCopy {
        region_copy(&self.region, self.offset as u64)
    }
}

impl PendingUploads {
    /// Forget everything queued, keeping the storage, and tell each
    /// image it no longer has an upload waiting.
    pub(crate) fn clear(&mut self) {
        for item in &self.items {
            if let Some(image) = item.image.upgrade() {
                image.queued.set(false);
            }
        }
        self.bytes.clear();
        self.items.clear();
    }
}

/// The barrier that orders one transfer write after another to the same
/// texels: two copies into overlapping regions are otherwise unordered.
pub(crate) fn write_after_write() -> vk::MemoryBarrier2<'static> {
    vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
}

/// Whether upload `index` writes texels an earlier upload since `since`
/// also wrote; `same_image` says whether two uploads share an image.
pub(crate) fn overlaps_earlier(
    regions: &[ImageRegion],
    since: usize,
    index: usize,
    same_image: &dyn Fn(usize, usize) -> bool,
) -> bool {
    (since..index)
        .any(|earlier| same_image(earlier, index) && regions[earlier].overlaps(&regions[index]))
}

/// The buffer-to-image copy for `region`, reading at `buffer_offset`.
fn region_copy(region: &ImageRegion, buffer_offset: u64) -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .buffer_offset(buffer_offset)
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(region.mip)
                .base_array_layer(region.layer)
                .layer_count(1),
        )
        .image_offset(vk::Offset3D {
            x: i32::try_from(region.x).unwrap_or(0),
            y: i32::try_from(region.y).unwrap_or(0),
            z: i32::try_from(region.z).unwrap_or(0),
        })
        .image_extent(vk::Extent3D {
            width: region.width,
            height: region.height,
            depth: region.depth,
        })
}

fn unsupported(what: &'static str) -> TargetError {
    TargetError::Unsupported { what }
}

/// Check one upload against its image; the error names the rule.
fn check_upload(inner: &ImageInner, region: &ImageRegion, len: usize) -> Result<(), TargetError> {
    let desc = &inner.desc;
    if desc.format.is_depth() || desc.samples != 1 {
        return Err(unsupported(
            "depth and multisampled images are filled by rendering, not by upload",
        ));
    }
    if region.mip >= desc.mip_levels || region.layer >= desc.layers {
        return Err(unsupported(
            "an image region names a mip level or layer the image does not have",
        ));
    }
    let extent = inner.mip_extent(region.mip);
    let depth = inner.mip_depth(region.mip);
    let inside = |start: u32, size: u32, limit: u32| {
        size > 0 && start.checked_add(size).is_some_and(|end| end <= limit)
    };
    if !inside(region.x, region.width, extent.width)
        || !inside(region.y, region.height, extent.height)
        || !inside(region.z, region.depth, depth)
    {
        return Err(unsupported(
            "an image region is empty or reaches outside its mip level",
        ));
    }
    if desc.format.is_compressed() {
        let whole = |start: u32, size: u32, limit: u32| {
            start.is_multiple_of(4) && (size.is_multiple_of(4) || start + size == limit)
        };
        if !whole(region.x, region.width, extent.width)
            || !whole(region.y, region.height, extent.height)
        {
            return Err(unsupported(
                "a block-compressed region covers whole 4x4 blocks",
            ));
        }
    }
    if len
        != desc
            .format
            .level_bytes(region.width, region.height, region.depth)
    {
        return Err(unsupported(
            "the bytes of an image region are its texels tightly packed, no more and no fewer",
        ));
    }
    Ok(())
}

/// One upload for the transfer lane.
struct LaneItem<'a> {
    image: &'a ImageInner,
    region: ImageRegion,
    bytes: &'a [u8],
}

/// Apply `items`, in order, in one submission on the transfer lane.
/// Every item must already have passed [`check_upload`].
fn upload_now(shared: &DeviceShared, items: &[LaneItem<'_>]) -> Result<(), TargetError> {
    if items.is_empty() {
        return Ok(());
    }
    // Each item starts on a 16-byte boundary of the staging buffer: a
    // multiple of every texel and block size there is.
    let mut offsets = Vec::with_capacity(items.len());
    let mut total = 0usize;
    for item in items {
        total = total.div_ceil(16) * 16;
        offsets.push(total);
        total += item.bytes.len();
    }
    // The tracked layouts move now; `undo` puts them back if the
    // submission never completes.
    let mut undo: Vec<(usize, usize, vk::ImageLayout)> = Vec::new();
    let mut to_dst = Vec::new();
    let mut to_rest = Vec::new();
    for (at, item) in items.iter().enumerate() {
        item.image.transition(
            ImageInner::one(item.region.mip, item.region.layer),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &mut to_dst,
            &mut |index, old| undo.push((at, index, old)),
        );
    }
    for item in items {
        item.image.transition(
            ImageInner::one(item.region.mip, item.region.layer),
            item.image.sampled_layout(),
            &mut to_rest,
            &mut |_, _| {},
        );
    }
    let regions: Vec<ImageRegion> = items.iter().map(|item| item.region).collect();
    let same_image = |a: usize, b: usize| core::ptr::eq(items[a].image, items[b].image);
    let device = &shared.device;
    let mut submitted = false;
    let ran = upload::run_tracked(
        shared,
        total as u64,
        &mut |session| {
            debug_assert!(total <= session.capacity);
            // SAFETY: category 2 (ash dispatch) and the staging copy:
            // the mapping is `session.capacity >= total` bytes (the lane
            // reserved it) and no submission is reading it; each item
            // lands at its own offset inside `total`; sources are caller
            // slices. The command buffer is recording, the staging
            // buffer and every image are live (borrowed for this call),
            // and every region was checked against its image.
            unsafe {
                for (item, &offset) in items.iter().zip(&offsets) {
                    core::ptr::copy_nonoverlapping(
                        item.bytes.as_ptr(),
                        session.mapped.add(offset),
                        item.bytes.len(),
                    );
                }
                if !to_dst.is_empty() {
                    device.cmd_pipeline_barrier2(
                        session.cmd,
                        &vk::DependencyInfo::default().image_memory_barriers(&to_dst),
                    );
                }
                let mut since = 0usize;
                for (at, (item, &offset)) in items.iter().zip(&offsets).enumerate() {
                    if overlaps_earlier(&regions, since, at, &same_image) {
                        let order = [write_after_write()];
                        device.cmd_pipeline_barrier2(
                            session.cmd,
                            &vk::DependencyInfo::default().memory_barriers(&order),
                        );
                        since = at;
                    }
                    device.cmd_copy_buffer_to_image(
                        session.cmd,
                        session.staging,
                        item.image.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[region_copy(&item.region, offset as u64)],
                    );
                }
                if !to_rest.is_empty() {
                    device.cmd_pipeline_barrier2(
                        session.cmd,
                        &vk::DependencyInfo::default().image_memory_barriers(&to_rest),
                    );
                }
            }
        },
        &mut |_| {},
        &mut || submitted = true,
    );
    // Put the layouts back only when the commands never reached the
    // queue: a submission whose wait timed out still runs, and leaves the
    // images where it moved them.
    if ran.is_err() && !submitted {
        for &(at, index, old) in undo.iter().rev() {
            items[at].image.set_layout_at(index, old);
        }
    }
    ran
}

/// Apply every queued upload now, through the transfer lane in one
/// submission, so that a synchronous operation issued after them also
/// lands after them.
pub(crate) fn flush_pending(shared: &DeviceShared) -> Result<(), TargetError> {
    if shared.pending_uploads.borrow().items.is_empty() {
        return Ok(());
    }
    // Taken out for the duration, so nothing below finds a borrowed
    // queue.
    let mut pending = std::mem::take(&mut *shared.pending_uploads.borrow_mut());
    let live: Vec<(Rc<ImageInner>, &PendingUpload)> = pending
        .items
        .iter()
        .filter(|item| !item.dead)
        .filter_map(|item| Some((item.image.upgrade()?, item)))
        .collect();
    let items: Vec<LaneItem<'_>> = live
        .iter()
        .map(|(image, item)| LaneItem {
            image,
            region: item.region,
            bytes: pending
                .bytes
                .get(item.offset..item.offset + item.len)
                .unwrap_or(&[]),
        })
        .collect();
    let result = upload_now(shared, &items);
    drop(items);
    drop(live);
    // Hand the storage back so the queue keeps its capacity. On failure
    // the uploads are gone with the submission that carried them, and
    // the error says so.
    pending.clear();
    *shared.pending_uploads.borrow_mut() = pending;
    result
}

impl Device {
    /// Apply every upload queued by [`Image::write_deferred`] now,
    /// through the transfer lane, without waiting for a frame — for a
    /// stretch where no frame is recorded (a minimised window, a loading
    /// screen that draws nothing).
    ///
    /// # Errors
    ///
    /// Transfer and device errors; the queued uploads are dropped with
    /// the submission that failed.
    pub fn flush_image_uploads(&self) -> Result<(), TargetError> {
        flush_pending(&self.shared)
    }
}

impl Image {
    /// Upload texels into a region of the image, at any time after
    /// creation — a whole level, or a rectangle of a font atlas or a
    /// dynamic texture. The rest of the image is untouched.
    ///
    /// `bytes` are the region's texels tightly packed, row by row (then
    /// slice by slice for a 3D image); for a block-compressed format, its
    /// 4x4 blocks. Synchronous: the bytes are on the GPU when this
    /// returns.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] naming the rule when the region or
    /// the byte count does not fit the image, or the image is a depth or
    /// multisampled one (those are filled by rendering); transfer and
    /// device errors otherwise.
    pub fn write(&self, region: ImageRegion, bytes: &[u8]) -> Result<(), TargetError> {
        self.write_many(&[(region, bytes)])
    }

    /// Upload several regions at once — the faces of a cube, the layers
    /// of an array, a batch of atlas rectangles — in one submission
    /// instead of one each. Each entry is a region and its tightly
    /// packed texels, as for [`write`](Self::write); later entries land
    /// over earlier ones where they overlap.
    ///
    /// # Errors
    ///
    /// As [`write`](Self::write); nothing is uploaded when any region is
    /// refused.
    pub fn write_many(&self, regions: &[(ImageRegion, &[u8])]) -> Result<(), TargetError> {
        for (region, bytes) in regions {
            check_upload(&self.inner, region, bytes.len())?;
        }
        flush_pending(&self.inner.shared)?;
        let items: Vec<LaneItem<'_>> = regions
            .iter()
            .map(|&(region, bytes)| LaneItem {
                image: &self.inner,
                region,
                bytes,
            })
            .collect();
        upload_now(&self.inner.shared, &items)
    }

    /// Queue an upload like [`write`](Self::write) without waiting for
    /// the GPU: the bytes are copied now and applied at the start of the
    /// next frame recorded on this device, before its passes — the way
    /// to change a texture every frame (a glyph atlas growing, a video
    /// or procedural texture) while frames are in flight, where a
    /// synchronous write would wait for them.
    ///
    /// Queued uploads are applied in order and stay queued until a frame
    /// carrying them has reached the GPU, so a frame that fails loses
    /// none. A queued write entirely covered by a later one is dropped.
    /// The queue is bounded: past a 32 MiB budget (no frame recorded for
    /// a long while) it is applied through the transfer lane instead,
    /// which waits for the GPU;
    /// [`Device::flush_image_uploads`](crate::Device::flush_image_uploads)
    /// does that on request. A later synchronous operation on any image
    /// applies the queue first; an image dropped before then is skipped.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] naming the rule when the region or
    /// the byte count does not fit the image, or the image is a depth or
    /// multisampled one; transfer errors when the budget forced the
    /// queue through the lane.
    pub fn write_deferred(&self, region: ImageRegion, bytes: &[u8]) -> Result<(), TargetError> {
        let inner = &self.inner;
        check_upload(inner, &region, bytes.len())?;
        let over_budget = {
            let pending = inner.shared.pending_uploads.borrow();
            pending.bytes.len().saturating_add(bytes.len()) > PENDING_UPLOAD_BUDGET
        };
        if over_budget {
            flush_pending(&inner.shared)?;
        }
        let mut pending = inner.shared.pending_uploads.borrow_mut();
        // A queued write this one covers entirely will never be seen.
        let target = Rc::as_ptr(inner);
        let mut live = 0usize;
        for item in &mut pending.items {
            if !item.dead && item.image.as_ptr() == target && region.covers(&item.region) {
                item.dead = true;
            }
            live += usize::from(!item.dead);
        }
        if live == 0 {
            // Nothing left that anyone would apply: reuse the storage
            // from the start (this image is queued again just below).
            pending.bytes.clear();
            pending.items.clear();
        }
        let offset = pending.bytes.len().div_ceil(16) * 16;
        pending.bytes.resize(offset, 0);
        pending.bytes.extend_from_slice(bytes);
        pending.items.push(PendingUpload {
            image: Rc::downgrade(inner),
            region,
            offset,
            len: bytes.len(),
            dead: false,
        });
        inner.queued.set(true);
        Ok(())
    }

    /// Upload mip levels `0..levels.len()` of one layer in a single
    /// submission; each entry is that whole level's texels.
    ///
    /// # Errors
    ///
    /// As [`write`](Self::write).
    pub fn write_levels(&self, layer: u32, levels: &[&[u8]]) -> Result<(), TargetError> {
        if levels.len() > self.inner.desc.mip_levels as usize {
            return Err(unsupported("more mip levels than the image has"));
        }
        let regions: Vec<(ImageRegion, &[u8])> = (0u32..)
            .zip(levels)
            .map(|(mip, bytes)| (ImageRegion::level(self, mip, layer), *bytes))
            .collect();
        self.write_many(&regions)
    }

    /// Fill mip levels `1..` from level 0 by successive linear
    /// downsampling blits, for every layer (and through the depth of a
    /// 3D image). A no-op for an image with one level.
    ///
    /// # Errors
    ///
    /// [`TargetError::FormatUnsupported`] when the adapter cannot blit
    /// the format with linear filtering; [`TargetError::Unsupported`]
    /// for depth, block-compressed or multisampled images, or an image
    /// with a layer whose level 0 was never written; transfer and device
    /// errors otherwise.
    #[expect(
        clippy::too_many_lines,
        reason = "one recorded blit chain; the per-level barriers and blits read top to bottom"
    )]
    pub fn generate_mips(&self) -> Result<(), TargetError> {
        let inner = &*self.inner;
        let desc = &inner.desc;
        if desc.format.is_depth() || desc.format.is_compressed() || desc.samples != 1 {
            return Err(unsupported(
                "mips are generated for uncompressed, single-sampled colour images",
            ));
        }
        if desc.mip_levels < 2 {
            return Ok(());
        }
        flush_pending(&inner.shared)?;
        if (0..desc.layers).any(|layer| inner.layout_of(0, layer) == vk::ImageLayout::UNDEFINED) {
            return Err(unsupported(
                "mips are generated from a level 0 that has been written",
            ));
        }
        // SAFETY: category 2 (ash dispatch): instance and physical device
        // live via the spine; the query has no failure mode.
        let features = unsafe {
            inner
                .shared
                .instance
                .get_physical_device_format_properties(inner.shared.physical, inner.vk_format)
        }
        .optimal_tiling_features;
        let wanted = vk::FormatFeatureFlags::BLIT_SRC
            | vk::FormatFeatureFlags::BLIT_DST
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        if !features.contains(wanted) {
            return Err(TargetError::FormatUnsupported {
                format: desc.format.name(),
            });
        }
        let resting = inner.sampled_layout();
        let device = &inner.shared.device;
        let levels = |first: u32, count: u32| SubRange {
            base_mip: first,
            mip_count: count,
            base_layer: 0,
            layer_count: desc.layers,
        };
        let corner = |level: u32| {
            let extent = inner.mip_extent(level);
            vk::Offset3D {
                x: i32::try_from(extent.width).unwrap_or(i32::MAX),
                y: i32::try_from(extent.height).unwrap_or(i32::MAX),
                z: i32::try_from(inner.mip_depth(level)).unwrap_or(i32::MAX),
            }
        };
        // Everything to TRANSFER_DST from wherever each subresource is;
        // `undo` restores the tracked layouts if the commands never reach
        // the queue.
        let mut undo: Vec<(usize, vk::ImageLayout)> = Vec::new();
        let mut all = Vec::new();
        inner.transition(
            inner.whole(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &mut all,
            &mut |index, old| undo.push((index, old)),
        );
        let mut submitted = false;
        let ran = upload::run_tracked(
            &inner.shared,
            0,
            &mut |session| {
                // SAFETY: category 2 (ash dispatch): the command buffer
                // is recording (the lane's contract); the image is live
                // through `self` and was created with transfer source and
                // destination usage; each blit reads a level this loop
                // just moved to TRANSFER_SRC and writes one still in
                // TRANSFER_DST; the infos are locals.
                unsafe {
                    if !all.is_empty() {
                        device.cmd_pipeline_barrier2(
                            session.cmd,
                            &vk::DependencyInfo::default().image_memory_barriers(&all),
                        );
                    }
                    for level in 1..desc.mip_levels {
                        let source = [inner.barrier(
                            levels(level - 1, 1),
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        )];
                        device.cmd_pipeline_barrier2(
                            session.cmd,
                            &vk::DependencyInfo::default().image_memory_barriers(&source),
                        );
                        let layers = |mip: u32| {
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .mip_level(mip)
                                .base_array_layer(0)
                                .layer_count(desc.layers)
                        };
                        let blit = [vk::ImageBlit::default()
                            .src_subresource(layers(level - 1))
                            .src_offsets([vk::Offset3D::default(), corner(level - 1)])
                            .dst_subresource(layers(level))
                            .dst_offsets([vk::Offset3D::default(), corner(level)])];
                        device.cmd_blit_image(
                            session.cmd,
                            inner.image,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            inner.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &blit,
                            vk::Filter::LINEAR,
                        );
                    }
                    let last = desc.mip_levels - 1;
                    let rest = [
                        inner.barrier(
                            levels(0, last),
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            resting,
                        ),
                        inner.barrier(
                            levels(last, 1),
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            resting,
                        ),
                    ];
                    device.cmd_pipeline_barrier2(
                        session.cmd,
                        &vk::DependencyInfo::default().image_memory_barriers(&rest),
                    );
                }
            },
            &mut |_| {},
            &mut || submitted = true,
        );
        match ran {
            Ok(()) => {
                inner.set_all_layouts(resting);
                Ok(())
            }
            // The commands reached the queue and will run (a wait that
            // timed out does not cancel them): the image ends resting.
            Err(error) if submitted => {
                inner.set_all_layouts(resting);
                Err(error)
            }
            Err(error) => {
                for &(index, old) in undo.iter().rev() {
                    inner.set_layout_at(index, old);
                }
                Err(error)
            }
        }
    }

    /// Read one mip level of one layer back into `out`, which is resized
    /// to exactly [`Format::level_bytes`](crate::Format::level_bytes) of
    /// that level: tightly packed rows in the image's own format (floats
    /// stay floats). A depth image yields its depth channel, four bytes
    /// per texel. A 3D image yields every slice of the level (`layer`
    /// zero). Synchronous.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] for a block-compressed or
    /// multisampled image, a level or layer the image does not have, or
    /// a level nothing was ever written or rendered into; transfer and
    /// device errors otherwise.
    pub fn read_back(&self, mip: u32, layer: u32, out: &mut Vec<u8>) -> Result<(), TargetError> {
        let inner = &*self.inner;
        let desc = &inner.desc;
        if desc.format.is_compressed() || desc.samples != 1 {
            return Err(unsupported(
                "block-compressed and multisampled images cannot be read back",
            ));
        }
        if mip >= desc.mip_levels || layer >= desc.layers {
            return Err(unsupported(
                "readback names a mip level or layer the image does not have",
            ));
        }
        flush_pending(&inner.shared)?;
        let before = inner.layout_of(mip, layer);
        if before == vk::ImageLayout::UNDEFINED {
            return Err(unsupported(
                "readback of a level nothing was written or rendered into",
            ));
        }
        let extent = inner.mip_extent(mip);
        let depth = if desc.kind == ImageKind::D3 {
            inner.mip_depth(mip)
        } else {
            1
        };
        let len = desc.format.level_bytes(extent.width, extent.height, depth);
        out.clear();
        out.resize(len, 0);
        let device = &inner.shared.device;
        let range = ImageInner::one(mip, layer);
        let mut copied = false;
        upload::run(
            &inner.shared,
            len as u64,
            &mut |session| {
                let region = [vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(if desc.format.is_depth() {
                                vk::ImageAspectFlags::DEPTH
                            } else {
                                vk::ImageAspectFlags::COLOR
                            })
                            .mip_level(mip)
                            .base_array_layer(layer)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: extent.width,
                        height: extent.height,
                        depth,
                    })];
                // The subresource goes to TRANSFER_SRC and straight back,
                // so its tracked layout never changes.
                let to_src = [inner.barrier(range, before, vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
                let back = [inner.barrier(range, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, before)];
                // SAFETY: category 2 (ash dispatch): the command buffer
                // is recording and the staging buffer is live and at
                // least `len` bytes (the lane's contract); the image is
                // live through `self` and was created with transfer
                // source usage; the level and layer were checked above;
                // the infos are locals.
                unsafe {
                    device.cmd_pipeline_barrier2(
                        session.cmd,
                        &vk::DependencyInfo::default().image_memory_barriers(&to_src),
                    );
                    device.cmd_copy_image_to_buffer(
                        session.cmd,
                        inner.image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        session.staging,
                        &region,
                    );
                    device.cmd_pipeline_barrier2(
                        session.cmd,
                        &vk::DependencyInfo::default().image_memory_barriers(&back),
                    );
                }
            },
            &mut |session| {
                if session.capacity >= len {
                    // SAFETY: the staging mapping is at least `len` bytes
                    // (checked on the line above); the lane waited for
                    // the copy and made it host-visible; `out` is exactly
                    // `len` bytes; the regions cannot overlap (device
                    // mapping vs host vector).
                    unsafe {
                        core::ptr::copy_nonoverlapping(session.mapped, out.as_mut_ptr(), len);
                    }
                    copied = true;
                }
            },
        )?;
        if copied {
            Ok(())
        } else {
            Err(creation("image readback", vk::Result::ERROR_UNKNOWN))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ImageRegion;

    #[test]
    fn regions_overlap_and_cover_only_within_one_subresource() {
        let a = ImageRegion::rect(0, 0, 0, 0, 4, 4);
        let inner = ImageRegion::rect(0, 0, 1, 1, 2, 2);
        let beside = ImageRegion::rect(0, 0, 4, 0, 4, 4);
        let other_level = ImageRegion::rect(1, 0, 0, 0, 4, 4);
        assert!(a.overlaps(&inner) && inner.overlaps(&a));
        assert!(a.covers(&inner) && !inner.covers(&a));
        assert!(!a.overlaps(&beside) && !a.covers(&beside));
        assert!(!a.overlaps(&other_level) && !a.covers(&other_level));
        // Sizes near the top of the range do not wrap.
        let huge = ImageRegion::rect(0, 0, u32::MAX, u32::MAX, u32::MAX, u32::MAX);
        assert!(!huge.overlaps(&a) && huge.covers(&huge));
    }
}
