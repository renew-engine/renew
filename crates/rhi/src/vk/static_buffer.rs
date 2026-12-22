//! Buffers whose contents persist: written at creation, read by any
//! number of frames, changed only by an explicit update.
//!
//! A per-frame [`Buffer`](crate::Buffer) keeps one region per frame in
//! flight and is rewritten every frame it is read. A [`StaticBuffer`] is
//! the other shape: one region in device-local memory, filled through
//! the transfer lane, for data that outlives a frame — extra vertex
//! streams of a static mesh, instance records of static scenery, lookup
//! tables, material constants.

use std::rc::{Rc, Weak};

use ash::vk;

use crate::error::TargetError;
use crate::vk::buffer::BufferInner;
use crate::vk::device::Device;
use crate::vk::offscreen::{creation, image_memory_type};
use crate::vk::texture::no_memory_type;
use crate::vk::upload;

/// Bound both the payload and bookkeeping, even for one-byte updates.
const QUEUE_LIMIT: usize = 32 * 1024 * 1024;
const MAX_WRITES: usize = 65_536;

#[derive(Default)]
pub(crate) struct PendingBuffers {
    pub(crate) bytes: Vec<u8>,
    pub(crate) writes: Vec<PendingWrite>,
}

pub(crate) struct PendingWrite {
    pub(crate) buffer: Weak<BufferInner>,
    pub(crate) src: usize,
    pub(crate) dst: usize,
    pub(crate) len: usize,
}

impl PendingBuffers {
    fn fits(&self, len: usize) -> bool {
        self.writes.len() < MAX_WRITES && len <= QUEUE_LIMIT - self.bytes.len()
    }

    fn check_space(&self, len: usize) -> Result<(), TargetError> {
        if self.fits(len) {
            Ok(())
        } else {
            Err(TargetError::Unsupported {
                what: "the deferred buffer upload queue is full",
            })
        }
    }

    /// A later synchronous update has reached the GPU queue. Any
    /// part the queue will write again must carry these newer bytes too.
    fn overlay(&mut self, buffer: &Rc<BufferInner>, offset: usize, bytes: &[u8]) {
        for write in &self.writes {
            if write.buffer.as_ptr() != Rc::as_ptr(buffer) {
                continue;
            }
            let start = write.dst.max(offset);
            let end = (write.dst + write.len).min(offset + bytes.len());
            if start < end {
                let from = write.src + (start - write.dst);
                self.bytes[from..from + (end - start)]
                    .copy_from_slice(&bytes[start - offset..end - offset]);
            }
        }
    }
}

/// A buffer in device-local memory whose contents persist across frames.
/// Usable as a vertex or index buffer of a draw and as a uniform block or
/// storage buffer of a bind group. Cloning shares the same buffer.
#[derive(Clone)]
pub struct StaticBuffer {
    pub(crate) inner: Rc<BufferInner>,
}

impl StaticBuffer {
    /// The buffer's length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.capacity
    }

    /// Whether the buffer holds no bytes. Never true: creation refuses an
    /// empty buffer.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.capacity == 0
    }

    /// Replace `bytes.len()` bytes starting at `offset`. Synchronous, and
    /// ordered with frames: a frame submitted before this call reads the
    /// old bytes, one submitted after it the new ones.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] when the range reaches past the end
    /// of the buffer; transfer and device errors otherwise.
    pub fn update(&self, offset: usize, bytes: &[u8]) -> Result<(), TargetError> {
        let inner = &*self.inner;
        self.check_range(offset, bytes)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let device = &inner.shared.device;
        upload::run_tracked(
            &inner.shared,
            bytes.len() as u64,
            &mut |session| {
                debug_assert!(bytes.len() <= session.capacity);
                // SAFETY: the staging mapping is at least `bytes.len()`
                // bytes (the lane reserved it) and no submission is
                // reading it; the source is a caller slice. The command
                // buffer is recording, both buffers are live, and the
                // destination range was checked against the buffer's
                // length above.
                unsafe {
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), session.mapped, bytes.len());
                    // Ordered after the reads of frames already submitted
                    // and before those of frames still to come.
                    upload::cmd_order_buffer_write(device, session.cmd, true);
                    device.cmd_copy_buffer(
                        session.cmd,
                        session.staging,
                        inner.buffer,
                        &[vk::BufferCopy::default()
                            .dst_offset(offset as u64)
                            .size(bytes.len() as u64)],
                    );
                    upload::cmd_order_buffer_write(device, session.cmd, false);
                }
            },
            &mut |_| {},
            // A fence wait or reset failure does not cancel the submission.
            // Replaying older queued bytes would undo this update.
            &mut || {
                inner
                    .shared
                    .pending_buffers
                    .borrow_mut()
                    .overlay(&self.inner, offset, bytes);
            },
        )
    }

    fn check_range(&self, offset: usize, bytes: &[u8]) -> Result<(), TargetError> {
        if offset
            .checked_add(bytes.len())
            .is_none_or(|end| end > self.len())
        {
            return Err(TargetError::Unsupported {
                what: "a static buffer update reaches past the end of the buffer",
            });
        }
        Ok(())
    }

    /// Copy the bytes now and update device memory before the next
    /// submitted [frame](crate::Frame) on this device. Earlier submissions
    /// read the previous contents. Overlapping writes, including synchronous
    /// [updates](Self::update), take effect in call order. A refused frame
    /// leaves writes queued. No fence is waited on by this call.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] for an out-of-range update or when the
    /// device queue would exceed 32 MiB or 65,536 non-empty writes. Submit
    /// a frame to retire queued writes, or use [`Self::update`].
    pub fn write_deferred(&self, offset: usize, bytes: &[u8]) -> Result<(), TargetError> {
        self.check_range(offset, bytes)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let mut pending = self.inner.shared.pending_buffers.borrow_mut();
        pending.check_space(bytes.len())?;
        let src = pending.bytes.len();
        pending.bytes.extend_from_slice(bytes);
        pending.writes.push(PendingWrite {
            buffer: Rc::downgrade(&self.inner),
            src,
            dst: offset,
            len: bytes.len(),
        });
        Ok(())
    }
}

impl core::fmt::Debug for StaticBuffer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StaticBuffer")
            .field("len", &self.inner.capacity)
            .finish_non_exhaustive()
    }
}

impl Device {
    /// Create a static buffer holding `bytes`, uploaded once through a
    /// staging buffer into device-local memory.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] for an empty buffer; creation,
    /// memory and transfer errors from the driver;
    /// [`TargetError::DeviceLost`] on a poisoned device.
    pub fn create_static_buffer(&self, bytes: &[u8]) -> Result<StaticBuffer, TargetError> {
        let buffer = self.allocate_static_buffer(bytes.len())?;
        buffer.update(0, bytes)?;
        Ok(buffer)
    }

    /// Whether a non-empty deferred static buffer upload of this length
    /// would fit now. Queuing another write may change the answer.
    #[must_use]
    pub fn can_defer_buffer_write(&self, len: usize) -> bool {
        self.shared.pending_buffers.borrow().fits(len)
    }

    /// Create a static buffer and queue its initial contents without
    /// waiting on a transfer. Its first frame applies the queued write.
    ///
    /// # Errors
    ///
    /// Allocation failures as for [`Self::create_static_buffer`], and
    /// queue limits as for [`StaticBuffer::write_deferred`].
    pub fn create_static_buffer_deferred(&self, bytes: &[u8]) -> Result<StaticBuffer, TargetError> {
        self.shared
            .pending_buffers
            .borrow()
            .check_space(bytes.len())?;
        let buffer = self.allocate_static_buffer(bytes.len())?;
        buffer.write_deferred(0, bytes)?;
        Ok(buffer)
    }

    fn allocate_static_buffer(&self, len: usize) -> Result<StaticBuffer, TargetError> {
        if len == 0 {
            return Err(TargetError::Unsupported {
                what: "a static buffer needs at least one byte",
            });
        }
        let shared = &self.shared;
        if shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        let device = &shared.device;
        let info = vk::BufferCreateInfo::default()
            .size(len as u64)
            .usage(
                vk::BufferUsageFlags::VERTEX_BUFFER
                    | vk::BufferUsageFlags::INDEX_BUFFER
                    | vk::BufferUsageFlags::UNIFORM_BUFFER
                    | vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the buffer.
        let buffer = unsafe { device.create_buffer(&info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateBuffer(static)", code))?;
        // From here the inner owns what exists: dropping it on an early
        // return destroys the buffer and frees the memory (a null memory
        // handle is legal to free).
        let mut inner = BufferInner {
            shared: Rc::clone(shared),
            buffer,
            memory: vk::DeviceMemory::null(),
            // Never mapped: the bytes arrive by GPU copy.
            mapped: core::ptr::null_mut(),
            // One region, shared by every frame slot.
            slot_stride: 0,
            capacity: len,
            owner: core::cell::Cell::new(None),
            frame_stamp: core::cell::Cell::new(0),
            retired: core::cell::Cell::new(false),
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
        let memory_type = image_memory_type(&memory_properties, requirements.memory_type_bits)
            .ok_or_else(|| no_memory_type("static buffer memory type"))?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: device live; info local.
        inner.memory = unsafe { device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkAllocateMemory(static)", code))?;
        // SAFETY: buffer and memory live; offset 0 within an allocation
        // sized from this buffer's own requirements.
        unsafe { device.bind_buffer_memory(buffer, inner.memory, 0) }
            .map_err(|code| creation("vkBindBufferMemory(static)", code))?;
        let buffer = StaticBuffer {
            inner: Rc::new(inner),
        };
        Ok(buffer)
    }
}
