//! Buffers whose contents persist: written at creation, read by any
//! number of frames, changed only by an explicit update.
//!
//! A per-frame [`Buffer`](crate::Buffer) keeps one region per frame in
//! flight and is rewritten every frame it is read. A [`StaticBuffer`] is
//! the other shape: one region in device-local memory, filled through
//! the transfer lane, for data that outlives a frame — extra vertex
//! streams of a static mesh, instance records of static scenery, lookup
//! tables, material constants.

use std::rc::Rc;

use ash::vk;

use crate::error::TargetError;
use crate::vk::buffer::BufferInner;
use crate::vk::device::Device;
use crate::vk::offscreen::{creation, image_memory_type};
use crate::vk::texture::no_memory_type;
use crate::vk::upload;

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
        if offset
            .checked_add(bytes.len())
            .is_none_or(|end| end > inner.capacity)
        {
            return Err(TargetError::Unsupported {
                what: "a static buffer update reaches past the end of the buffer",
            });
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let device = &inner.shared.device;
        upload::run(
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
        )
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
        if bytes.is_empty() {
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
            .size(bytes.len() as u64)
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
            capacity: bytes.len(),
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
        buffer.update(0, bytes)?;
        Ok(buffer)
    }
}
