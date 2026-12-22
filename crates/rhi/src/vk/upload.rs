//! The device's one-off transfer lane: a command buffer, a fence and a
//! growable host-visible staging buffer, used synchronously.
//!
//! Everything that moves bytes between the host and device-local memory
//! outside a frame — texture uploads, partial updates, mip generation,
//! image readback, static mesh uploads — records into this lane, submits,
//! and waits. Work reaches the queue in call order, so an upload issued
//! between two frames lands between them on the GPU as well.

use ash::vk;

use crate::error::TargetError;
use crate::vk::device::{DeviceShared, FENCE_TIMEOUT_NS};
use crate::vk::offscreen::{creation, pick_memory_type};
use crate::vk::texture::no_memory_type;

/// The smallest staging buffer ever created.
const MIN_STAGING_BYTES: u64 = 64 * 1024;

/// Above this size the staging buffer is replaced by a smaller one once
/// a request needs less than a quarter of it.
const SHRINK_ABOVE_BYTES: u64 = 8 * 1024 * 1024;

/// The stages and accesses through which a draw reads a buffer.
fn buffer_readers() -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    (
        vk::PipelineStageFlags2::VERTEX_INPUT
            | vk::PipelineStageFlags2::VERTEX_SHADER
            | vk::PipelineStageFlags2::FRAGMENT_SHADER,
        vk::AccessFlags2::VERTEX_ATTRIBUTE_READ
            | vk::AccessFlags2::INDEX_READ
            | vk::AccessFlags2::UNIFORM_READ
            | vk::AccessFlags2::SHADER_STORAGE_READ,
    )
}

/// Order a transfer write into a buffer after every read of it recorded
/// earlier (`before`), or every later read after the write (`!before`).
/// Submission order alone does not order a write in one command buffer
/// against a read in another; a barrier does.
///
/// # Safety
///
/// `cmd` is a command buffer of `device` in the recording state.
pub(crate) unsafe fn cmd_order_buffer_write(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    before: bool,
) {
    let (read_stages, read_access) = buffer_readers();
    let write = (
        vk::PipelineStageFlags2::ALL_TRANSFER,
        vk::AccessFlags2::TRANSFER_WRITE,
    );
    let ((src_stage, src_access), (dst_stage, dst_access)) = if before {
        ((read_stages | write.0, read_access | write.1), write)
    } else {
        (write, (read_stages, read_access))
    };
    let barriers = [vk::MemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)];
    // SAFETY: the caller's contract; the info is a local.
    unsafe {
        device.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().memory_barriers(&barriers),
        );
    }
}

/// The lane's Vulkan objects, owned by the device spine and created on
/// first use.
pub(crate) struct UploadContext {
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    mapped: *mut u8,
    capacity: u64,
    /// Set when a submit never provably completed; the lane then refuses
    /// further work, because its command buffer and staging memory may
    /// still be in use.
    wedged: bool,
}

/// What a recording closure works with.
pub(crate) struct Session {
    /// The command buffer being recorded.
    pub(crate) cmd: vk::CommandBuffer,
    /// The staging buffer: a transfer source and destination.
    pub(crate) staging: vk::Buffer,
    /// The staging buffer's mapping, `capacity` bytes long.
    pub(crate) mapped: *mut u8,
    /// The staging buffer's length in bytes; at least what was asked for.
    pub(crate) capacity: usize,
}

impl UploadContext {
    fn create(shared: &DeviceShared) -> Result<Self, TargetError> {
        let device = &shared.device;
        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(shared.queue_family);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the pool.
        let pool = unsafe { device.create_command_pool(&pool_info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateCommandPool(upload)", code))?;
        let cmd_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: pool live; info local.
        let cmd = unsafe { device.allocate_command_buffers(&cmd_info) }
            .ok()
            .and_then(|buffers| buffers.into_iter().next());
        let Some(cmd) = cmd else {
            // SAFETY: the pool was created above and nothing uses it.
            unsafe { device.destroy_command_pool(pool, Some(&shared.alloc_cbs())) };
            return Err(TargetError::Creation {
                call: "vkAllocateCommandBuffers(upload)",
                code: 0,
            });
        };
        // SAFETY: device live; default (unsignaled) info local.
        let fence = match unsafe {
            device.create_fence(&vk::FenceCreateInfo::default(), Some(&shared.alloc_cbs()))
        } {
            Ok(fence) => fence,
            Err(code) => {
                // SAFETY: the pool was created above and nothing uses it.
                unsafe { device.destroy_command_pool(pool, Some(&shared.alloc_cbs())) };
                return Err(creation("vkCreateFence(upload)", code));
            }
        };
        Ok(Self {
            pool,
            cmd,
            fence,
            staging: vk::Buffer::null(),
            staging_memory: vk::DeviceMemory::null(),
            mapped: core::ptr::null_mut(),
            capacity: 0,
            wedged: false,
        })
    }

    /// Make the staging buffer at least `bytes` long. The previous one is
    /// free to die: every submit through this lane is waited for.
    fn reserve(&mut self, shared: &DeviceShared, bytes: u64) -> Result<(), TargetError> {
        // Kept while it fits — unless an outlier left it large and this
        // request needs less than a quarter of it.
        let oversized = self.capacity > SHRINK_ABOVE_BYTES
            && bytes.max(MIN_STAGING_BYTES).saturating_mul(4) <= self.capacity;
        if bytes <= self.capacity && !oversized {
            return Ok(());
        }
        let device = &shared.device;
        self.release_staging(shared);
        let capacity = bytes.max(MIN_STAGING_BYTES).next_power_of_two();
        let info = vk::BufferCreateInfo::default()
            .size(capacity)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: category 2: device live; info local.
        let buffer = unsafe { device.create_buffer(&info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateBuffer(staging)", code))?;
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
        );
        let Some(memory_type) = memory_type else {
            // SAFETY: the buffer was created above and is unbound.
            unsafe { device.destroy_buffer(buffer, Some(&shared.alloc_cbs())) };
            return Err(no_memory_type("staging memory type"));
        };
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: device live; info local.
        let memory = match unsafe { device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) } {
            Ok(memory) => memory,
            Err(code) => {
                // SAFETY: the buffer was created above and is unbound.
                unsafe { device.destroy_buffer(buffer, Some(&shared.alloc_cbs())) };
                return Err(creation("vkAllocateMemory(staging)", code));
            }
        };
        // SAFETY: buffer and memory live; offset 0 within an allocation
        // sized from this buffer's requirements; the memory is
        // HOST_VISIBLE and not mapped; WHOLE_SIZE maps all of it.
        let mapped = unsafe {
            device.bind_buffer_memory(buffer, memory, 0).and_then(|()| {
                device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            })
        };
        let mapped = match mapped {
            Ok(mapped) => mapped,
            Err(code) => {
                // SAFETY: both were created above; nothing else holds them.
                unsafe {
                    device.destroy_buffer(buffer, Some(&shared.alloc_cbs()));
                    device.free_memory(memory, Some(&shared.alloc_cbs()));
                }
                return Err(creation("vkMapMemory(staging)", code));
            }
        };
        self.staging = buffer;
        self.staging_memory = memory;
        self.mapped = mapped.cast::<u8>();
        self.capacity = capacity;
        Ok(())
    }

    fn release_staging(&mut self, shared: &DeviceShared) {
        if self.staging != vk::Buffer::null() {
            // SAFETY: category 2: both handles were created by `reserve`
            // with these callbacks; no submit references them (each one
            // through this lane was waited for); freeing the memory
            // releases the mapping.
            unsafe {
                shared
                    .device
                    .destroy_buffer(self.staging, Some(&shared.alloc_cbs()));
                shared
                    .device
                    .free_memory(self.staging_memory, Some(&shared.alloc_cbs()));
            }
        }
        self.staging = vk::Buffer::null();
        self.staging_memory = vk::DeviceMemory::null();
        self.mapped = core::ptr::null_mut();
        self.capacity = 0;
    }

    /// Destroy everything. Called by the spine's teardown after its
    /// wait-idle, before the device is destroyed.
    pub(crate) fn destroy(&mut self, shared: &DeviceShared) {
        self.release_staging(shared);
        // SAFETY: category 2: the fence and pool were created by `create`
        // with these callbacks and the device is idle.
        unsafe {
            shared
                .device
                .destroy_fence(self.fence, Some(&shared.alloc_cbs()));
            shared
                .device
                .destroy_command_pool(self.pool, Some(&shared.alloc_cbs()));
        }
    }
}

/// Wait for the queue after a submission whose fence wait failed.
///
/// The caller's buffer, mesh or image is what that submission reads or
/// writes, and the caller is free to drop it the moment this lane
/// returns an error; destroying it while the copy may still run is a
/// use-after-free on the device. So the lane quiesces before it reports,
/// as the first-path texture upload does before its own teardown.
/// Best effort: a failure is logged, and the lane stays wedged so its
/// next use waits again before reusing the fence.
fn quiesce_after_incomplete(shared: &DeviceShared) {
    // SAFETY: category 2 (ash dispatch): device live via the spine;
    // blocking until every queue is idle.
    if let Err(code) = unsafe { shared.device.device_wait_idle() } {
        shared.note_result(code);
        renew_diag::error!(
            target: "renew-rhi",
            "wait-idle after an incomplete upload failed: {code:?}"
        );
    }
}

/// Record, submit and wait.
///
/// `record` fills the staging buffer and records commands into the
/// session's command buffer; `after` runs once the GPU has finished, with
/// the staging mapping readable (the lane ends every submission with the
/// barrier that makes transfer writes visible to the host).
///
/// # Errors
///
/// Creation failures of the lane itself, command or submission failures,
/// [`TargetError::Timeout`] when the GPU exceeds the watchdog (the lane
/// is then wedged and refuses further work), and
/// [`TargetError::DeviceLost`].
pub(crate) fn run(
    shared: &DeviceShared,
    staging_bytes: u64,
    record: &mut dyn FnMut(&Session),
    after: &mut dyn FnMut(&Session),
) -> Result<(), TargetError> {
    run_tracked(shared, staging_bytes, record, after, &mut || {})
}

/// [`run`], calling `on_submit` as soon as the submission reaches the
/// queue. Update tracked state here, before any wait or diagnostic. A
/// timeout does not cancel the commands, and a sink may queue more work.
/// The callback must neither panic nor reenter the upload lane.
///
/// # Errors
///
/// As [`run`].
#[expect(
    clippy::too_many_lines,
    reason = "one submission: recover, reserve, record, submit, wait"
)]
pub(crate) fn run_tracked(
    shared: &DeviceShared,
    staging_bytes: u64,
    record: &mut dyn FnMut(&Session),
    after: &mut dyn FnMut(&Session),
    on_submit: &mut dyn FnMut(),
) -> Result<(), TargetError> {
    if shared.lost.poisoned() {
        return Err(TargetError::DeviceLost);
    }
    let mut slot = shared.upload.borrow_mut();
    if slot.is_none() {
        *slot = Some(UploadContext::create(shared)?);
    }
    let Some(context) = slot.as_mut() else {
        return Err(TargetError::Creation {
            call: "upload lane",
            code: 0,
        });
    };
    if context.wedged {
        // A wedge is not for life: once the device is provably idle the
        // lane's command buffer, fence and staging memory are no longer
        // in use, and the lane can be used again.
        // SAFETY: category 2 (ash dispatch): device and fence live and
        // owned by the spine and this lane.
        let idle = unsafe { shared.device.device_wait_idle() };
        if let Err(code) = idle {
            shared.note_result(code);
            return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                TargetError::DeviceLost
            } else {
                TargetError::Timeout {
                    call: "upload lane wedged by an earlier incomplete submission",
                }
            });
        }
        // SAFETY: as above; nothing is pending on the fence after the
        // successful wait.
        unsafe { shared.device.reset_fences(&[context.fence]) }
            .map_err(|code| creation("vkResetFences(upload)", code))?;
        context.wedged = false;
    }
    context.reserve(shared, staging_bytes)?;
    let session = Session {
        cmd: context.cmd,
        staging: context.staging,
        mapped: context.mapped,
        capacity: usize::try_from(context.capacity).unwrap_or(usize::MAX),
    };
    let device = &shared.device;
    // SAFETY: category 2 for every call below: device, command buffer,
    // fence and staging buffer are live and owned by this lane; the crate
    // is single-threaded; every info struct is a local outliving its call.
    unsafe {
        device
            .reset_command_buffer(context.cmd, vk::CommandBufferResetFlags::empty())
            .map_err(|code| creation("vkResetCommandBuffer(upload)", code))?;
        device
            .begin_command_buffer(
                context.cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|code| creation("vkBeginCommandBuffer(upload)", code))?;
    }
    record(&session);
    // SAFETY: as above.
    unsafe {
        if context.staging != vk::Buffer::null() {
            // Make any transfer write into the staging buffer visible to
            // host reads through the mapping.
            let host = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)
                .buffer(context.staging)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            device.cmd_pipeline_barrier2(
                context.cmd,
                &vk::DependencyInfo::default().buffer_memory_barriers(&host),
            );
        }
        device
            .end_command_buffer(context.cmd)
            .map_err(|code| creation("vkEndCommandBuffer(upload)", code))?;
        let cmd_infos = [vk::CommandBufferSubmitInfo::default().command_buffer(context.cmd)];
        let submit = vk::SubmitInfo2::default().command_buffer_infos(&cmd_infos);
        device
            .queue_submit2(shared.queue, &[submit], context.fence)
            .map_err(|code| {
                shared.note_result(code);
                if code == vk::Result::ERROR_DEVICE_LOST {
                    TargetError::DeviceLost
                } else {
                    creation("vkQueueSubmit2(upload)", code)
                }
            })?;
        on_submit();
        match device.wait_for_fences(&[context.fence], true, FENCE_TIMEOUT_NS) {
            Ok(()) => {}
            Err(vk::Result::TIMEOUT) => {
                context.wedged = true;
                drop(slot);
                quiesce_after_incomplete(shared);
                return Err(TargetError::Timeout {
                    call: "vkWaitForFences(upload)",
                });
            }
            Err(code) => {
                shared.note_result(code);
                context.wedged = true;
                drop(slot);
                quiesce_after_incomplete(shared);
                return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                    TargetError::DeviceLost
                } else {
                    creation("vkWaitForFences(upload)", code)
                });
            }
        }
        if let Err(code) = device.reset_fences(&[context.fence]) {
            context.wedged = true;
            return Err(creation("vkResetFences(upload)", code));
        }
    }
    after(&session);
    Ok(())
}
