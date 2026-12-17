//! Static meshes in device-local memory.
//!
//! The vertex and index bytes are copied into a staging buffer and from
//! there, on the GPU, into one buffer the host never maps — where vertex
//! fetch is fastest on adapters with dedicated memory. Indices may be 16
//! or 32 bits wide.

use std::rc::Rc;

use ash::vk;

use crate::error::TargetError;
use crate::vk::device::Device;
use crate::vk::mesh::{Mesh, MeshDesc, MeshInner};
use crate::vk::offscreen::{creation, image_memory_type};
use crate::vk::texture::no_memory_type;
use crate::vk::upload;

fn refused(call: &'static str) -> TargetError {
    TargetError::Creation { call, code: 0 }
}

/// What a checked description resolves to.
struct Plan<'a> {
    vertex_count: u32,
    index_count: u32,
    index_offset: u64,
    index_bytes: &'a [u8],
    index_type: vk::IndexType,
    total: u64,
}

/// Check a description; the error names the first problem. Every index
/// is checked against the vertex count: an out-of-range index reads
/// memory no validation layer watches.
fn plan<'a>(desc: &MeshDesc<'a>) -> Result<Plan<'a>, TargetError> {
    if desc.vertex_stride == 0 {
        return Err(refused("create_mesh(zero vertex stride)"));
    }
    let stride = desc.vertex_stride as usize;
    if desc.vertices.is_empty() || !desc.vertices.len().is_multiple_of(stride) {
        return Err(refused(
            "create_mesh(vertex length is not a whole, non-zero number of records)",
        ));
    }
    let vertex_count = u32::try_from(desc.vertices.len() / stride)
        .map_err(|_| refused("create_mesh(vertex count exceeds u32)"))?;
    if !desc.indices.is_empty() && !desc.indices16.is_empty() {
        return Err(refused("create_mesh(both 16-bit and 32-bit indices)"));
    }
    let (index_bytes, index_len, index_type, in_range) = if desc.indices16.is_empty() {
        (
            crate::vk::frame::bytes::of_u32(desc.indices),
            desc.indices.len(),
            vk::IndexType::UINT32,
            desc.indices.iter().all(|&index| index < vertex_count),
        )
    } else {
        (
            crate::vk::frame::bytes::of_u16(desc.indices16),
            desc.indices16.len(),
            vk::IndexType::UINT16,
            desc.indices16
                .iter()
                .all(|&index| u32::from(index) < vertex_count),
        )
    };
    if index_len == 0 {
        return Err(refused("create_mesh(no indices)"));
    }
    if !in_range {
        return Err(refused("create_mesh(index past the last vertex)"));
    }
    let index_count =
        u32::try_from(index_len).map_err(|_| refused("create_mesh(index count exceeds u32)"))?;
    let index_offset = (desc.vertices.len() as u64).next_multiple_of(4);
    let total = index_offset
        .checked_add(index_bytes.len() as u64)
        .ok_or_else(|| refused("create_mesh(total size overflows)"))?;
    Ok(Plan {
        vertex_count,
        index_count,
        index_offset,
        index_bytes,
        index_type,
        total,
    })
}

impl Device {
    /// The device-local creation path behind [`Device::create_mesh`].
    pub(crate) fn create_mesh_device_local(
        &self,
        desc: &MeshDesc<'_>,
    ) -> Result<Mesh, TargetError> {
        let plan = plan(desc)?;
        let shared = &self.shared;
        if shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        let device = &shared.device;
        let info = vk::BufferCreateInfo::default()
            .size(plan.total)
            .usage(
                vk::BufferUsageFlags::VERTEX_BUFFER
                    | vk::BufferUsageFlags::INDEX_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_DST,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info is a local; the callbacks' ledger outlives the buffer.
        let buffer = unsafe { device.create_buffer(&info, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkCreateBuffer(mesh)", code))?;
        // From here the inner owns what exists: dropping it on an early
        // return destroys the buffer and frees the memory (a null memory
        // handle is legal to free).
        let mut inner = MeshInner {
            shared: Rc::clone(shared),
            buffer,
            memory: vk::DeviceMemory::null(),
            index_offset: plan.index_offset,
            index_count: plan.index_count,
            vertex_count: plan.vertex_count,
            vertex_stride: desc.vertex_stride,
            index_type: plan.index_type,
            frame_stamp: core::cell::Cell::new(0),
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
        // Device-local where the adapter has such a type; any type the
        // buffer allows otherwise (the copy below never maps it).
        let memory_type = image_memory_type(&memory_properties, requirements.memory_type_bits)
            .ok_or_else(|| no_memory_type("mesh memory type"))?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type);
        // SAFETY: device live; info local.
        inner.memory = unsafe { device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) }
            .map_err(|code| creation("vkAllocateMemory(mesh)", code))?;
        // SAFETY: buffer and memory live; offset 0 within an allocation
        // sized from this buffer's own requirements.
        unsafe { device.bind_buffer_memory(buffer, inner.memory, 0) }
            .map_err(|code| creation("vkBindBufferMemory(mesh)", code))?;

        let vertex_len = desc.vertices.len();
        let index_at = usize::try_from(plan.index_offset).unwrap_or(usize::MAX);
        let total = usize::try_from(plan.total).unwrap_or(usize::MAX);
        upload::run(
            shared,
            plan.total,
            &mut |session| {
                debug_assert!(total <= session.capacity);
                // SAFETY: the staging mapping is at least `plan.total`
                // bytes (the lane reserved it); the two copies land in
                // `0..vertex_len` and `index_at..total`, which do not
                // overlap; no submission is reading the mapping (the lane
                // waits for each); sources are caller slices. The command
                // buffer is recording, and both buffers are live and at
                // least `plan.total` bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        desc.vertices.as_ptr(),
                        session.mapped,
                        vertex_len,
                    );
                    core::ptr::copy_nonoverlapping(
                        plan.index_bytes.as_ptr(),
                        session.mapped.add(index_at),
                        plan.index_bytes.len(),
                    );
                    device.cmd_copy_buffer(
                        session.cmd,
                        session.staging,
                        buffer,
                        &[vk::BufferCopy::default().size(plan.total)],
                    );
                    // The first draw to read the mesh is ordered after
                    // this write.
                    upload::cmd_order_buffer_write(device, session.cmd, false);
                }
            },
            &mut |_| {},
        )?;
        Ok(Mesh {
            inner: Rc::new(inner),
        })
    }
}
