//! The window render target: surface, swapchain, and the
//! record-passes-then-present loop, `FRAMES_IN_FLIGHT` frames in
//! flight.
//!
//! The target owns a keep-alive handle to the native window — so no
//! window is torn down under a live surface while its surface epoch
//! lasts; a platform ending the epoch has the owner drop the target.
//!
//! Error discipline: a mid-frame driver failure quiesces the GPU and
//! tears the swapchain down (the target goes dormant, exactly like a
//! minimized window), so no semaphore or fence is ever left carrying a
//! stale pending operation into the next frame. A later
//! [`WindowTarget::resize`] rebuilds everything fresh.

use std::rc::Rc;

use ash::vk;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::config::{Extent, SurfaceTransform};
use crate::error::TargetError;
use crate::vk::depth::{self, DepthResources};
use crate::vk::device::{Device, DeviceShared, FENCE_TIMEOUT_NS};
use crate::vk::pass::{self, MAX_RETAINED_RESOURCES, RenderDesc, Retained};
use crate::vk::pipeline::{INSTANCE_BINDING, TargetFormat, VERTEX_BINDING};
use crate::vk::transition;

/// The engine's spelling of a surface transform.
///
/// Anything that is not one of the four rotations — the mirrored
/// variants, or an inherit that a driver leaves to the platform — reads
/// as the identity, because a renderer that cannot fold it must not be
/// told it has been folded. The narrowing is deliberate and stated: the
/// four rotations are what handheld panels report, and the rest would
/// be a promise no consumer here can keep.
const fn from_vk_transform(transform: vk::SurfaceTransformFlagsKHR) -> SurfaceTransform {
    if transform.as_raw() == vk::SurfaceTransformFlagsKHR::ROTATE_90.as_raw() {
        SurfaceTransform::Rotate90
    } else if transform.as_raw() == vk::SurfaceTransformFlagsKHR::ROTATE_180.as_raw() {
        SurfaceTransform::Rotate180
    } else if transform.as_raw() == vk::SurfaceTransformFlagsKHR::ROTATE_270.as_raw() {
        SurfaceTransform::Rotate270
    } else {
        SurfaceTransform::Identity
    }
}

fn creation(call: &'static str, code: vk::Result) -> TargetError {
    match code {
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => TargetError::OutOfDeviceMemory { call },
        _ => TargetError::Creation {
            call,
            code: code.as_raw(),
        },
    }
}

/// What a [`WindowTarget::render`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// The frame is on its way to the screen.
    Presented,
    /// The swapchain no longer matches the surface (resize, minimize),
    /// or the target is dormant; call [`WindowTarget::resize`] with the
    /// current size. Nothing was presented.
    NeedsResize,
}

/// The live swapchain and everything sized or bound to it; absent
/// while the target is dormant (zero-sized window, or a mid-frame
/// failure that forced a teardown).
struct Chain {
    swapchain: vk::SwapchainKHR,
    extent: Extent,
    /// The transform this chain was built declaring, which is the one
    /// the surface reported at build time. Kept because a caller that
    /// draws unrotated content into a chain declaring a rotation gets a
    /// sideways image, and it can only avoid that if it can ask.
    transform: SurfaceTransform,
    views: Vec<vk::ImageView>,
    images: Vec<vk::Image>,
    /// One acquire semaphore **per frame in flight**, not per image.
    ///
    /// `vkAcquireNextImageKHR` signals this *before* the image index is
    /// known, so indexing it by image would be circular: it belongs to
    /// the frame slot.
    ///
    /// Chain-owned, as the single semaphore was and for the same
    /// reason: a teardown after a mid-frame failure retires every
    /// pending signal operation along with it, and the next chain starts
    /// with fresh unsignaled semaphores. Moving the ring onto the target
    /// so it survives a rebuild reopens that question — a semaphore
    /// signalled against a destroyed swapchain is not simply reusable.
    image_available: [vk::Semaphore; FRAMES_IN_FLIGHT],
    /// One per swapchain image: the present engine may still wait on
    /// the semaphore for image N after our fence signals, so per-image
    /// signaling is the simplest correct scheme.
    render_finished: Vec<vk::Semaphore>,
    /// One depth image **per frame slot**, when the adapter offers a
    /// format: two frames in flight write depth concurrently, so a
    /// shared image would race. Chain-scoped like the semaphores —
    /// created in `build_chain`, destroyed in `destroy_chain` — so all
    /// layout and first-use state dies with the chain, which is what
    /// makes the transition-from-UNDEFINED-every-frame claim true
    /// across resize and dormancy.
    depth: Vec<DepthResources>,
}

/// How many frames the CPU may have submitted and not yet waited for.
///
/// **Not the swapchain image count.** That is chosen by the driver and
/// the surface; this is chosen by us, and the two are different numbers
/// that happen to be small. Every per-frame resource below multiplies by
/// this one; `render_finished` multiplies by the other.
///
/// Two rather than three: presentation is FIFO, so a third frame buys
/// queueing depth that shows up as latency rather than throughput at this
/// scale. A capability claim, not a measured one — no frame-time budget
/// exists to justify a specific number yet.
const FRAMES_IN_FLIGHT: usize = 2;

/// The ring this target indexes must be at least as deep as the frames it
/// keeps in flight.
///
/// **Checked at build time, because the alternative is silent corruption.**
/// `frame` indexes per-frame buffers' slot regions, whose count is
/// `MAX_FRAME_SLOTS` in another module — two independent literals with no
/// relation between them until this line. Raising this constant alone
/// reads as a local change and turns every per-frame copy into a write
/// past the allocation; a runtime assert would catch it only in a debug
/// build, which is not where the damage happens.
const _: () = assert!(
    FRAMES_IN_FLIGHT <= crate::vk::buffer::MAX_FRAME_SLOTS,
    "the presentation ring is deeper than the per-frame buffers it indexes"
);

/// The same count as Vulkan wants it. Derived rather than written twice,
/// and checked where a mistake costs nothing: a second literal is a
/// hand-maintained pair, and a runtime conversion would put a panic on
/// the creation path for a question the compiler can answer.
const FRAMES_IN_FLIGHT_U32: u32 = {
    assert!(FRAMES_IN_FLIGHT <= u32::MAX as usize);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the assertion above rejects any value that would truncate, at compile time"
    )]
    {
        FRAMES_IN_FLIGHT as u32
    }
};

/// A window-backed render target. `FRAMES_IN_FLIGHT` frames in flight;
/// presentation is FIFO (vsync) — the guaranteed-available mode.
pub struct WindowTarget {
    shared: Rc<DeviceShared>,
    /// Keep-alive for the platform window backing `surface`.
    _window: Box<dyn core::any::Any>,
    surface_loader: ash::khr::surface::Instance,
    swapchain_loader: ash::khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    format: TargetFormat,
    vk_format: vk::Format,
    color_space: vk::ColorSpaceKHR,
    chain: Option<Chain>,
    pool: vk::CommandPool,
    /// One recording per frame slot: a buffer must not be re-recorded
    /// while a submit reading it is still outstanding.
    cmds: [vk::CommandBuffer; FRAMES_IN_FLIGHT],
    /// Created unsignaled; `pending[i]` tracks whether a submit is
    /// outstanding on fence `i`. The invariant at every public-call
    /// boundary, now per slot: **`pending[i] == false` implies fence `i`
    /// is unsignaled with nothing outstanding.**
    ///
    /// Two distinct questions come off this, and they were one question
    /// when there was one fence. *"May I record into slot i?"* is
    /// `!pending[i]`, and it is the frame path. *"Is anything
    /// outstanding at all?"* is `pending.iter().any(..)`, and it is the
    /// teardown path — retiring one fence where several may be pending
    /// is the defect this split exists to prevent.
    fences: [vk::Fence; FRAMES_IN_FLIGHT],
    pending: [bool; FRAMES_IN_FLIGHT],
    /// Buffers a slot's recorded work references, retained so a caller
    /// dropping its handle cannot free memory the submit still reads.
    /// Fixed-width per slot — the frame contract refuses more distinct
    /// buffers than fit. Released only when the work has PROVABLY
    /// ended: a successful fence wait, a successful quiesce, a lost
    /// device, or the top of a copy phase whose slot either had its
    /// fence waited this call or never submitted (the acquire-failure
    /// early returns leave stale entries with `pending` false — the
    /// field invariant on `pending` is what makes releasing them
    /// sound). Deliberately NOT cleared beside `pending` after a failed
    /// non-lost quiesce: `pending` answers "may I record?", retention
    /// answers "may memory die?", and the failed-quiesce corner is
    /// where those two questions have different answers.
    retained: [[Option<Retained>; MAX_RETAINED_RESOURCES]; FRAMES_IN_FLIGHT],
    /// Set when a frame aborted and the recovery quiesce FAILED without
    /// a lost device: the GPU may still be executing, so fences were not
    /// reset, flags were not cleared, the chain was not destroyed and
    /// retained memory was not released — the validation layer wrote
    /// three VUIDs against the path that used to do all four. Everything
    /// waits, intact, for the next PROVEN quiesce: `resize`'s, whose
    /// wait-idle must succeed before it retires anything.
    dormant: bool,
    /// The slot the next frame records into; advances after each submit.
    frame: usize,
    /// The general frame path's bookkeeping, one per frame slot, reused
    /// frame after frame.
    general: [crate::vk::frame::FrameState; FRAMES_IN_FLIGHT],
    /// The present mode asked for; every chain is built with it, or with
    /// FIFO where the surface does not offer it.
    wanted_present_mode: crate::config::PresentMode,
    /// The present mode the current chain was built with.
    present_mode: crate::config::PresentMode,
    /// Whether chains are built with transfer-source usage, so a frame
    /// can be read back. Off until the first capture asks for it.
    capture_usage: bool,
    /// Whether the current chain's images can be read back.
    chain_readable: bool,
    /// The host-visible buffer a captured frame is copied into, created
    /// on first use.
    capture: Option<Capture>,
    /// This target's liveness, by which per-frame buffers know their
    /// owner: not an address, so the target may be moved between frames,
    /// and not a serial, so a buffer passes to the next target once this
    /// one is dropped (a window target restored after a lost surface).
    life: crate::vk::buffer::TargetLife,
}

/// The readback buffer of the capture path.
struct Capture {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *const u8,
    capacity: u64,
}

impl Device {
    /// Create a render target over a window. `window` is any owner of
    /// native window handles — the platform's `NativeWindow` (cloned)
    /// is the intended argument — and is held alive by the target.
    ///
    /// # Errors
    ///
    /// [`TargetError::PresentUnsupported`] when the device cannot
    /// present to this surface (no swapchain extension, no queue
    /// support, or no compatible surface format);
    /// [`TargetError::SurfaceCreation`] when the surface itself cannot
    /// be created; creation errors otherwise.
    #[expect(
        clippy::too_many_lines,
        reason = "one linear bring-up ladder; splitting it hides the creation order the failure paths must mirror"
    )]
    pub fn create_window_target<W>(
        &self,
        window: W,
        extent: Extent,
    ) -> Result<WindowTarget, TargetError>
    where
        W: HasDisplayHandle + HasWindowHandle + 'static,
    {
        let shared = &self.shared;
        if shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }

        // The swapchain device extension is only enabled when the
        // physical device offers it; re-check rather than assume.
        // SAFETY: category 2 (ash dispatch): instance and physical
        // device live via the spine.
        let extensions = unsafe {
            shared
                .instance
                .enumerate_device_extension_properties(shared.physical)
        }
        .map_err(|code| creation("vkEnumerateDeviceExtensionProperties", code))?;
        let has_swapchain = extensions.iter().any(|ext| {
            ext.extension_name_as_c_str()
                .is_ok_and(|name| name == ash::khr::swapchain::NAME)
        });
        if !has_swapchain {
            return Err(TargetError::PresentUnsupported {
                reason: "the device does not offer the swapchain extension",
            });
        }

        let display = window
            .display_handle()
            .map_err(|_| TargetError::SurfaceCreation { code: 0 })?
            .as_raw();
        let raw_window = window
            .window_handle()
            .map_err(|_| TargetError::SurfaceCreation { code: 0 })?
            .as_raw();
        // SAFETY: category 3 (the one surface-creation site): entry and
        // instance live via the spine. Handle validity: the raw handles
        // were just produced through raw-window-handle's borrow-scoped
        // accessors on `window`, which the target takes ownership of
        // below and keeps for the surface's whole life — and no safe
        // implementation of the handle traits can produce a handle that
        // outlives the window it borrows from without itself using
        // `unsafe` incorrectly. (For the intended argument — the
        // platform's `NativeWindow`, an owning keep-alive within its
        // surface epoch — validity is direct for the surface's life.)
        let surface = unsafe {
            ash_window::create_surface(
                &shared.entry,
                &shared.instance,
                display,
                raw_window,
                Some(&shared.alloc_cbs()),
            )
        }
        .map_err(|code| TargetError::SurfaceCreation {
            code: code.as_raw(),
        })?;
        let surface_loader = ash::khr::surface::Instance::new(&shared.entry, &shared.instance);
        let swapchain_loader = ash::khr::swapchain::Device::new(&shared.instance, &shared.device);
        // From here on, failure must destroy the surface.
        let fail = |target: &Self, error: TargetError| {
            // SAFETY: surface live, nothing else references it yet.
            unsafe {
                surface_loader.destroy_surface(surface, Some(&target.shared.alloc_cbs()));
            }
            error
        };

        // SAFETY: category 2: physical device and surface live.
        let supported = unsafe {
            surface_loader.get_physical_device_surface_support(
                shared.physical,
                shared.queue_family,
                surface,
            )
        }
        .map_err(|code| fail(self, creation("vkGetPhysicalDeviceSurfaceSupportKHR", code)))?;
        if !supported {
            return Err(fail(
                self,
                TargetError::PresentUnsupported {
                    reason: "the graphics queue cannot present to this surface",
                },
            ));
        }

        // SAFETY: category 2: as above.
        let formats =
            unsafe { surface_loader.get_physical_device_surface_formats(shared.physical, surface) }
                .map_err(|code| {
                    fail(self, creation("vkGetPhysicalDeviceSurfaceFormatsKHR", code))
                })?;
        let Some((surface_format, format)) = choose_surface_format(&formats) else {
            return Err(fail(
                self,
                TargetError::PresentUnsupported {
                    reason: "no 8-bit sRGB surface format",
                },
            ));
        };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(shared.queue_family);
        // SAFETY: category 2: device live; info local.
        let pool = unsafe {
            shared
                .device
                .create_command_pool(&pool_info, Some(&shared.alloc_cbs()))
        }
        .map_err(|code| fail(self, creation("vkCreateCommandPool", code)))?;
        let fail_pool = |target: &Self, error: TargetError| {
            // SAFETY: pool then surface, both live and unshared on this
            // failure path.
            unsafe {
                target
                    .shared
                    .device
                    .destroy_command_pool(pool, Some(&target.shared.alloc_cbs()));
            }
            fail(target, error)
        };

        let cmd_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(FRAMES_IN_FLIGHT_U32);
        // SAFETY: category 2: pool live; info local.
        // ash sizes the vector it returns from the create info's own
        // `command_buffer_count`, so a success always carries exactly
        // the buffers asked for; a short success would be a broken ash
        // rather than a broken driver, and it reports through the same
        // return as a driver failure rather than costing a branch of its
        // own.
        let allocated =
            unsafe { shared.device.allocate_command_buffers(&cmd_info) }.and_then(|buffers| {
                <[vk::CommandBuffer; FRAMES_IN_FLIGHT]>::try_from(buffers)
                    .map_err(|_| vk::Result::ERROR_UNKNOWN)
            });
        let cmds = match allocated {
            Ok(cmds) => cmds,
            Err(code) => {
                return Err(fail_pool(self, creation("vkAllocateCommandBuffers", code)));
            }
        };

        // Unsignaled: every `pending` entry starts false, and the
        // protocol only waits when a submit is actually outstanding.
        // Built one at a time so a failure part-way destroys the ones
        // already made -- `Partial` cannot express a half-built ring.
        let mut fences = [vk::Fence::null(); FRAMES_IN_FLIGHT];
        for slot in 0..FRAMES_IN_FLIGHT {
            // SAFETY: category 2: device live; default info local.
            match unsafe {
                shared
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), Some(&shared.alloc_cbs()))
            } {
                Ok(fence) => fences[slot] = fence,
                Err(code) => {
                    for made in &fences[..slot] {
                        // SAFETY: category 2: device live; each handle
                        // was created just above with these callbacks
                        // and nothing has been submitted against it.
                        unsafe {
                            shared
                                .device
                                .destroy_fence(*made, Some(&shared.alloc_cbs()));
                        }
                    }
                    return Err(fail_pool(self, creation("vkCreateFence", code)));
                }
            }
        }

        let mut target = WindowTarget {
            shared: Rc::clone(shared),
            _window: Box::new(window),
            surface_loader,
            swapchain_loader,
            surface,
            format,
            vk_format: surface_format.format,
            color_space: surface_format.color_space,
            chain: None,
            pool,
            cmds,
            fences,
            pending: [false; FRAMES_IN_FLIGHT],
            retained: std::array::from_fn(|_| std::array::from_fn(|_| None)),
            dormant: false,
            frame: 0,
            general: std::array::from_fn(|_| crate::vk::frame::FrameState::default()),
            wanted_present_mode: crate::config::PresentMode::Vsync,
            present_mode: crate::config::PresentMode::Vsync,
            capture_usage: false,
            chain_readable: false,
            capture: None,
            life: crate::vk::buffer::TargetLife::default(),
        };
        // Build the initial chain; zero extents stay dormant. From here
        // the target's Drop owns cleanup on failure.
        if extent.width > 0 && extent.height > 0 {
            target.build_chain(extent)?;
        }
        Ok(target)
    }
}

impl WindowTarget {
    /// The swapchain's color format — build the draw pipeline against
    /// this.
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        self.format
    }

    /// The rotation this target's swapchain declares.
    ///
    /// **The presentation engine believes it**: content drawn without
    /// the matching counter-rotation arrives on screen turned by this
    /// much. Identity on every desktop surface and while dormant, so a
    /// caller that folds it correctly is correct everywhere and a
    /// caller that ignores it is only wrong where a panel rotates.
    #[must_use]
    pub fn transform(&self) -> SurfaceTransform {
        if self.dormant {
            return SurfaceTransform::Identity;
        }
        self.chain
            .as_ref()
            .map_or(SurfaceTransform::Identity, |chain| chain.transform)
    }

    /// The current drawable size; zero while dormant.
    #[must_use]
    pub fn extent(&self) -> Extent {
        // A parked target keeps its chain object alive purely so nothing
        // GPU-referenced is destroyed without proof; publicly it is as
        // dormant as one whose chain is gone, and it reports the same.
        if self.dormant {
            return Extent {
                width: 0,
                height: 0,
            };
        }
        self.chain.as_ref().map_or(
            Extent {
                width: 0,
                height: 0,
            },
            |chain| chain.extent,
        )
    }

    /// Recreate the swapchain for a new window size. A zero extent
    /// (minimized window) tears the swapchain down; the target stays
    /// dormant — [`render`](Self::render) reports
    /// [`PresentOutcome::NeedsResize`] — until a non-zero resize.
    ///
    /// # Errors
    ///
    /// Creation errors from the driver; [`TargetError::DeviceLost`] on
    /// a poisoned device.
    pub fn resize(&mut self, extent: Extent) -> Result<(), TargetError> {
        if self.shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        // Quiesce before touching anything the GPU might still read.
        // SAFETY: category 2: device live; single-threaded contract.
        let idle = unsafe { self.shared.device.device_wait_idle() };
        if let Err(code) = idle {
            self.shared.note_result(code);
            return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                TargetError::DeviceLost
            } else {
                creation("vkDeviceWaitIdle", code)
            });
        }
        self.retire_fence_after_idle();
        self.destroy_chain();
        self.dormant = false;
        if extent.width == 0 || extent.height == 0 {
            return Ok(());
        }
        self.build_chain(extent)
    }

    /// Record the frame's passes, submit once, and present.
    ///
    /// Every item's pipeline must come from this target's device and
    /// target [`format`](Self::format) — contract violations, checked
    /// in dev builds.
    ///
    /// # Panics
    ///
    /// The frame-shape contract is asserted before any fence is waited
    /// or written — among its refusals: a frame needs at least one
    /// pass, and at least one surface pass; a surface pass carries
    /// exactly one color attachment, an image pass none (its one
    /// attachment rides its target); `LoadOp::Load` is refused on each
    /// identity's first use in the frame, and on a render image whose
    /// last targeting pass discarded; clear values must match their
    /// attachment's kind and a depth clear its documented range; an
    /// item's pipeline depth state must match its pass, its format an
    /// image pass's kind, and a depth-only pipeline draws only into
    /// depth images; one buffer carries one write per frame, whichever
    /// channel wrote it (pointer-identical data may repeat across items;
    /// differing data is refused); an item names geometry exactly when its
    /// pipeline declares per-vertex input, and a mesh's vertex stride
    /// equals the stride that pipeline's layout packs to; an item names
    /// bindings exactly when its pipeline declares any descriptor slot,
    /// exactly as many as it declares, and of the classes it declares —
    /// sampled slots first, a uniform block last; an item carries uniform
    /// data exactly when its pipeline declares a block and exactly that
    /// many bytes, and the buffer its block binding reads holds exactly
    /// that many per frame; the per-image walk is one-way — a frame
    /// writes an image before reading it, never in the same pass, never
    /// re-targeting after a read, storing whatever a later pass loads
    /// or samples — over at most
    /// [`MAX_FRAME_RENDER_IMAGES`](crate::MAX_FRAME_RENDER_IMAGES)
    /// distinct images; and a frame carries at most the retention
    /// table's width of distinct resources — per-frame buffers, meshes,
    /// bindings and pass-target images together, the repeatable classes
    /// counting once however many mentions. Frame data longer than its
    /// buffer's per-frame capacity also panics through a retained
    /// assertion: the length bounds a copy into mapped device memory,
    /// which makes it a memory-safety boundary rather than a contract
    /// nicety.
    ///
    /// # Errors
    ///
    /// [`TargetError::DepthUnsupported`] when a pass carries depth and
    /// the adapter refused the whole format chain — returned before any
    /// frame work begins, so the target is untouched.
    /// [`TargetError::Timeout`] when the GPU exceeds the watchdog;
    /// [`TargetError::DeviceLost`] on device loss; submission errors
    /// otherwise — any such mid-frame failure also tears the swapchain
    /// down (the target goes dormant until resized). A stale swapchain
    /// is not an error — it is [`PresentOutcome::NeedsResize`].
    #[expect(
        clippy::too_many_lines,
        reason = "one recorded frame; wait, acquire, record, submit, present read top to bottom"
    )]
    pub fn render(&mut self, desc: &RenderDesc<'_>) -> Result<PresentOutcome, TargetError> {
        if self.shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        // Before any fence is waited or written: a dormant target's ring
        // state is deliberately frozen mid-flight, and only `resize` may
        // thaw it.
        if self.dormant {
            return Ok(PresentOutcome::NeedsResize);
        }
        pass::check_frame_contract(desc);
        let wants_depth = desc.passes.iter().any(|pass| pass.depth.is_some());
        if wants_depth && self.shared.depth_format.is_none() {
            return Err(TargetError::DepthUnsupported {
                chain: depth::CHAIN_NAMES,
            });
        }
        for pass in desc.passes {
            let surface_pass = matches!(pass.target, pass::PassTarget::Surface);
            for item in pass.items {
                debug_assert!(
                    Rc::ptr_eq(&self.shared, &item.pipeline.shared),
                    "pipeline and target come from different devices"
                );
                // Image passes matched their format against their image
                // in the contract; the surface's own format is this
                // target's to assert.
                debug_assert!(
                    !surface_pass || item.pipeline.format == self.format,
                    "pipeline targets {:?}, swapchain is {:?}",
                    item.pipeline.format,
                    self.format
                );
            }
        }
        // Wait for the previous frame if one is outstanding; after
        // this, the fence is unsignaled with nothing pending, so every
        // early return below leaves the protocol consistent.
        // SAFETY: category 2 (ash dispatch) for every call below: all
        // handles live and owned by this target or its chain;
        // single-threaded by the crate contract; every info struct is a
        // local outliving its call.
        unsafe {
            let frame = self.frame;
            if self.pending[frame] {
                match self.shared.device.wait_for_fences(
                    &[self.fences[frame]],
                    true,
                    FENCE_TIMEOUT_NS,
                ) {
                    Ok(()) => {}
                    Err(vk::Result::TIMEOUT) => {
                        return Err(TargetError::Timeout {
                            call: "vkWaitForFences",
                        });
                    }
                    Err(code) => {
                        self.shared.note_result(code);
                        return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                            TargetError::DeviceLost
                        } else {
                            creation("vkWaitForFences", code)
                        });
                    }
                }
                if let Err(code) = self.shared.device.reset_fences(&[self.fences[frame]]) {
                    return Err(creation("vkResetFences", code));
                }
                self.pending[frame] = false;
                // The wait succeeded, so slot `frame`'s previous work has
                // provably ended: the memory it read may die.
                for slot in &mut self.retained[frame] {
                    *slot = None;
                }
            }

            let Some(chain) = self.chain.as_ref() else {
                return Ok(PresentOutcome::NeedsResize);
            };
            // Per-frame bytes land here and not one line earlier: after
            // the fence wait AND the chain check. A dormant target's
            // flags can claim nothing is outstanding after a failed
            // quiesce, and the chain check is what stands between that
            // state and a copy into memory the GPU may still read.
            //
            // The copy phase opens by releasing the slot's table — a
            // release site beside the three proven ones, and its proof
            // is the field invariant, not a wait: on the path where the
            // fence WAS waited this call, the wait's own release above
            // already emptied the row and this is a no-op; a live entry
            // here is a stale one left by the acquire-failure early
            // returns below, where no submit was ever made, and
            // `pending[frame] == false` means fence `frame` is
            // unsignaled with nothing outstanding — the same footing as
            // the overwrite this table's predecessor performed from this
            // position. Clearing first also scopes the table to exactly
            // this frame's fills.
            for slot in &mut self.retained[frame] {
                *slot = None;
            }
            let mut retained_count = 0usize;
            // One per render, beside the retention counter and for the
            // same reason: a resource named by several items is handled
            // once, not once per mention.
            let mut blocks_written = crate::vk::buffer::BlockWrites::new();
            for pass in desc.passes {
                // A pass-target image is retained by the pass itself,
                // the offscreen loop's reasoning on the asynchronous
                // path — where a skipped hold is memory freed under a
                // live submit.
                if let pass::PassTarget::Image(image, _) = &pass.target {
                    debug_assert!(
                        Rc::ptr_eq(&image.inner.shared, &self.shared),
                        "render image and target come from different devices"
                    );
                    let resource = Retained::Image(Rc::clone(&image.inner));
                    if !pass::already_retained(&resource, &self.retained[frame][..retained_count]) {
                        self.retained[frame][retained_count] = Some(resource);
                        retained_count += 1;
                    }
                }
                for item in pass.items {
                    if let Some(mesh) = item.mesh {
                        debug_assert!(
                            Rc::ptr_eq(&mesh.inner.shared, &self.shared),
                            "mesh and target come from different devices"
                        );
                    }
                    if let Some(bindings) = &item.bindings {
                        for binding in bindings.iter() {
                            debug_assert!(
                                Rc::ptr_eq(&binding.inner.shared, &self.shared),
                                "binding and target come from different devices"
                            );
                        }
                    }
                    // Retention is enumerated by one shared function with
                    // a total match over the item's shape, so a resource
                    // class added to `Item` cannot be skipped here
                    // silently — which on this path would free memory
                    // under a live submit. A mesh or binding named by
                    // several items is retained once; the frame contract
                    // bounded the distinct count, and the recognition
                    // rule is one shared definition.
                    for resource in pass::retained_of(item).into_iter().flatten() {
                        if pass::already_retained(
                            &resource,
                            &self.retained[frame][..retained_count],
                        ) {
                            continue;
                        }
                        self.retained[frame][retained_count] = Some(resource);
                        retained_count += 1;
                    }
                    // The uniform block's bytes, into this frame's
                    // region of whichever buffer the item's uniform
                    // binding reads.
                    //
                    // SAFETY: the wait above proved slot `frame`'s
                    // previous work ended, and the retention loop above
                    // recorded every binding this item names — which is
                    // what holds the block's buffer alive past the
                    // submit.
                    // **Not an ash dispatch, unlike everything else the
                    // blanket above covers** — a raw write into mapped
                    // memory, with preconditions of its own. Its offscreen
                    // twin sits in a block of its own; this one cannot,
                    // because a nested `unsafe` inside the blanket is a
                    // lint error, so the comment carries the whole weight
                    // here.
                    //
                    // SAFETY: the wait above proved slot `frame`'s
                    // previous work ended; `frame < FRAMES_IN_FLIGHT`, and
                    // a build-time assert holds that inside the ring's
                    // depth; and the retention loop above recorded every
                    // binding this item names, which is what holds the
                    // block's buffer alive past the submit.
                    crate::vk::buffer::write_uniform_blocks(
                        item,
                        &self.shared,
                        &self.life,
                        frame,
                        &mut blocks_written,
                    );
                    let Some(data) = &item.frame_data else {
                        continue;
                    };
                    let inner = &data.buffer.inner;
                    debug_assert!(
                        Rc::ptr_eq(&inner.shared, &self.shared),
                        "buffer and target come from different devices"
                    );
                    let claimed = inner.claim(&self.life);
                    debug_assert!(
                        claimed,
                        "a per-frame buffer belongs to one live target: its slot regions are \
                         owned by whichever target last submitted against them"
                    );
                    // Retained in release: this length bounds the copy
                    // below, which makes it a memory-safety boundary,
                    // not a contract nicety.
                    assert!(
                        data.bytes.len() <= inner.capacity,
                        "frame data exceeds the buffer's per-frame capacity"
                    );
                    // SAFETY: the mapping covers `slot_stride *
                    // MAX_FRAME_SLOTS` bytes; `frame < MAX_FRAME_SLOTS`
                    // and the assert above bounds the length within one
                    // slot region, so the write stays inside the
                    // allocation and cannot touch a neighbouring slot.
                    // The wait above proved no submit reads this region;
                    // the memory is HOST_COHERENT, so no flush. The
                    // stride is 64-aligned and doubled, far inside usize
                    // on every supported target; the cast is a lint
                    // formality, not a risk.
                    #[allow(clippy::cast_possible_truncation)]
                    let slot_byte_offset = (inner.slot_stride * frame as u64) as usize;
                    std::ptr::copy_nonoverlapping(
                        data.bytes.as_ptr(),
                        inner.mapped.add(slot_byte_offset),
                        data.bytes.len(),
                    );
                    // Retention for this buffer was recorded above,
                    // before the copy: the submit this frame records will
                    // read the region until its fence retires, and the
                    // memory must outlive any caller drop until then.
                }
            }
            let acquired = self.swapchain_loader.acquire_next_image(
                chain.swapchain,
                FENCE_TIMEOUT_NS,
                chain.image_available[frame],
                vk::Fence::null(),
            );
            let (index, suboptimal) = match acquired {
                Ok(pair) => pair,
                // No semaphore signal is queued on any of these
                // returns, so the chain stays consistent.
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    return Ok(PresentOutcome::NeedsResize);
                }
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    return Err(TargetError::Timeout {
                        call: "vkAcquireNextImageKHR",
                    });
                }
                Err(code) => {
                    self.shared.note_result(code);
                    return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                        TargetError::DeviceLost
                    } else {
                        creation("vkAcquireNextImageKHR", code)
                    });
                }
            };
            // From here to the submit, `image_available` carries a
            // pending signal that only the submit will retire: any
            // failure must tear the chain down (which quiesces first),
            // never merely return.
            // The SWAPCHAIN IMAGE index -- not the frame slot, and not
            // bounded by `FRAMES_IN_FLIGHT`. It was called `slot` until
            // 2026-08-01, when introducing the frame ring let it shadow
            // the frame's own slot and index frame-sized arrays by
            // image: three images into two slots, caught by the present
            // suites. Both names now say which they are.
            let image_index = index as usize;
            let (Some(&image), Some(&view), Some(&finished)) = (
                chain.images.get(image_index),
                chain.views.get(image_index),
                chain.render_finished.get(image_index),
            ) else {
                return Err(self.abort_frame(TargetError::Creation {
                    call: "vkAcquireNextImageKHR(index)",
                    code: 0,
                }));
            };
            let image_available = chain.image_available[frame];
            let cmd = self.cmds[frame];
            let swapchain = chain.swapchain;
            let chain_extent = chain.extent;
            let device = &self.shared.device;

            if let Err(code) =
                device.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
            {
                return Err(self.abort_frame(creation("vkResetCommandBuffer", code)));
            }
            if let Err(code) = device.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            ) {
                return Err(self.abort_frame(creation("vkBeginCommandBuffer", code)));
            }

            // UNDEFINED → COLOR_ATTACHMENT_OPTIMAL. Deliberately NOT
            // the pure core's first-use masks: the source stage is
            // COLOR_ATTACHMENT_OUTPUT — the same stage the acquire
            // semaphore wait is scoped to — which chains this barrier
            // after the semaphore and orders the layout transition
            // against the presentation engine's outstanding reads of
            // this image (the classic write-after-present hazard). The
            // literal is pinned by unit test beside the core.
            let masks = transition::acquire_chained_color_first_use();
            let to_color = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(masks.src_stage)
                .src_access_mask(masks.src_access)
                .dst_stage_mask(masks.dst_stage)
                .dst_access_mask(masks.dst_access)
                .old_layout(masks.old_layout)
                .new_layout(masks.new_layout)
                .image(image)
                .subresource_range(color_range());
            let barriers = [to_color];
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );

            // The walk: for each pass, its boundary barriers from the
            // shared frame walk (the same state machine the contract
            // proved), then its attachments, then its items — every one
            // following the pass's target. One deliberate exception:
            // the surface's FIRST use was already transitioned by the
            // acquire-chained barrier above, whose source stage exists
            // for semaphore chaining — so the walk's surface first-use
            // pair is recognised and skipped, never re-emitted.
            let mut walk = pass::FrameWalk::new();
            for (index, pass) in desc.passes.iter().enumerate() {
                let uses = walk.advance_target(index, pass);
                let mut barriers = [vk::ImageMemoryBarrier2::default(); pass::MAX_PASS_BARRIERS];
                let mut barrier_count = 0usize;
                if let Some((from, to)) = uses.color {
                    // The acquire-chained exception: exactly the
                    // surface's first use, nothing else.
                    let acquire_chained =
                        matches!(from, transition::ImageUse::ColorAttachmentFirstUse);
                    if !acquire_chained {
                        let masks = transition::pass_boundary(from, to);
                        let barrier_image = match &pass.target {
                            pass::PassTarget::Surface => image,
                            pass::PassTarget::Image(target_image, _) => target_image.inner.image,
                        };
                        barriers[barrier_count] = vk::ImageMemoryBarrier2::default()
                            .src_stage_mask(masks.src_stage)
                            .src_access_mask(masks.src_access)
                            .dst_stage_mask(masks.dst_stage)
                            .dst_access_mask(masks.dst_access)
                            .old_layout(masks.old_layout)
                            .new_layout(masks.new_layout)
                            .image(barrier_image)
                            .subresource_range(color_range());
                        barrier_count += 1;
                    }
                }
                if let Some((from, to)) = uses.depth {
                    let masks = transition::pass_boundary(from, to);
                    // Total for surface passes by the depth-availability
                    // check before recording began; an image pass
                    // carries its own depth image in its target.
                    let (barrier_image, format) = match &pass.target {
                        pass::PassTarget::Surface => {
                            let depth_slot = &chain.depth[frame];
                            (depth_slot.image, depth_slot.format)
                        }
                        pass::PassTarget::Image(target_image, _) => {
                            (target_image.inner.image, target_image.inner.format)
                        }
                    };
                    barriers[barrier_count] = vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(masks.src_stage)
                        .src_access_mask(masks.src_access)
                        .dst_stage_mask(masks.dst_stage)
                        .dst_access_mask(masks.dst_access)
                        .old_layout(masks.old_layout)
                        .new_layout(masks.new_layout)
                        .image(barrier_image)
                        .subresource_range(depth::barrier_range(format));
                    barrier_count += 1;
                }
                let (samples, sample_count) = walk.advance_sampling(index, pass);
                for sample in samples.iter().take(sample_count).flatten() {
                    let masks = transition::pass_boundary(sample.uses.0, sample.uses.1);
                    barriers[barrier_count] = vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(masks.src_stage)
                        .src_access_mask(masks.src_access)
                        .dst_stage_mask(masks.dst_stage)
                        .dst_access_mask(masks.dst_access)
                        .old_layout(masks.old_layout)
                        .new_layout(masks.new_layout)
                        .image(sample.image)
                        .subresource_range(sample.range);
                    barrier_count += 1;
                }
                if barrier_count > 0 {
                    device.cmd_pipeline_barrier2(
                        cmd,
                        &vk::DependencyInfo::default()
                            .image_memory_barriers(&barriers[..barrier_count]),
                    );
                }

                // Attachments and geometry follow the target, the
                // offscreen loop's shape with this chain's own images.
                let mut color_attachments: [vk::RenderingAttachmentInfo<'_>; 1] =
                    [vk::RenderingAttachmentInfo::default()];
                let mut color_attachment_count = 0usize;
                let mut depth_attachment = None;
                let extent = match &pass.target {
                    pass::PassTarget::Surface => {
                        let color = &pass.color[0];
                        color_attachments[0] = vk::RenderingAttachmentInfo::default()
                            .image_view(view)
                            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                            .load_op(color.load.to_vk())
                            .store_op(color.store.to_vk())
                            .clear_value(pass::vk_clear_color(color));
                        color_attachment_count = 1;
                        depth_attachment = pass.depth.as_ref().map(|attachment| {
                            let depth_slot = &chain.depth[frame];
                            vk::RenderingAttachmentInfo::default()
                                .image_view(depth_slot.view)
                                .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                                .load_op(attachment.load.to_vk())
                                .store_op(attachment.store.to_vk())
                                .clear_value(pass::vk_clear_depth(attachment))
                        });
                        chain_extent
                    }
                    pass::PassTarget::Image(target_image, attachment) => {
                        if target_image.kind() == crate::RenderImageKind::Depth {
                            depth_attachment = Some(
                                vk::RenderingAttachmentInfo::default()
                                    .image_view(target_image.inner.view)
                                    .image_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                                    .load_op(attachment.load.to_vk())
                                    .store_op(attachment.store.to_vk())
                                    .clear_value(pass::vk_clear_depth(attachment)),
                            );
                        } else {
                            color_attachments[0] = vk::RenderingAttachmentInfo::default()
                                .image_view(target_image.inner.view)
                                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                                .load_op(attachment.load.to_vk())
                                .store_op(attachment.store.to_vk())
                                .clear_value(pass::vk_clear_color(attachment));
                            color_attachment_count = 1;
                        }
                        target_image.extent()
                    }
                };
                let area = vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D {
                        width: extent.width,
                        height: extent.height,
                    },
                };
                let mut rendering_info = vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(&color_attachments[..color_attachment_count]);
                if let Some(depth_attachment) = &depth_attachment {
                    rendering_info = rendering_info.depth_attachment(depth_attachment);
                }
                device.cmd_begin_rendering(cmd, &rendering_info);
                if !pass.items.is_empty() {
                    // Extents are far below f32's exact-integer range;
                    // the casts are lossless in practice.
                    #[allow(clippy::cast_precision_loss)]
                    let viewport = vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: extent.width as f32,
                        height: extent.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    };
                    device.cmd_set_viewport(cmd, 0, &[viewport]);
                    device.cmd_set_scissor(cmd, 0, &[area]);
                }
                for item in pass.items {
                    device.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        item.pipeline.pipeline,
                    );
                    if let Some(bindings) = &item.bindings {
                        item.pipeline.bind_bindings(cmd, bindings, frame);
                    }
                    if let Some(bytes) = item.push_data {
                        // The contract proved presence and length match
                        // the pipeline's declared range; the bytes are
                        // copied into the command stream here, so no
                        // retention slot is spent.
                        item.pipeline.push_frame_constants(cmd, bytes);
                    }
                    if let Some(mesh) = item.mesh {
                        // No slot arithmetic: a mesh was written once at
                        // creation and has one region, so this bind is
                        // identical on both targets. The asymmetry below
                        // is the per-frame ring's alone.
                        device.cmd_bind_vertex_buffers(
                            cmd,
                            VERTEX_BINDING,
                            &[mesh.inner.buffer],
                            &[0],
                        );
                        device.cmd_bind_index_buffer(
                            cmd,
                            mesh.inner.buffer,
                            mesh.inner.index_offset,
                            mesh.inner.index_type,
                        );
                    }
                    let instances = match &item.frame_data {
                        Some(data) => {
                            // A plain record-time offset — sound only
                            // because this buffer is re-recorded every
                            // frame, so each recording bakes in its own
                            // slot's region.
                            device.cmd_bind_vertex_buffers(
                                cmd,
                                INSTANCE_BINDING,
                                &[data.buffer.inner.buffer],
                                &[data.buffer.inner.slot_stride * frame as u64],
                            );
                            data.instances
                        }
                        None => 1,
                    };
                    // The count comes from whichever half owns it: the
                    // geometry for a mesh draw, the shader for a stage
                    // that writes its own vertex list.
                    if let Some(mesh) = item.mesh {
                        let (indices, first) = super::pass::indexed_draw(item, mesh);
                        device.cmd_draw_indexed(cmd, indices, instances, first, 0, 0);
                    } else {
                        device.cmd_draw(cmd, item.pipeline.vertex_count, instances, 0, 0);
                    }
                }
                device.cmd_end_rendering(cmd);
            }

            // COLOR_ATTACHMENT_OPTIMAL → PRESENT_SRC; not a pass — the
            // terminal literal, pinned by unit test beside the core it
            // is excluded from. The signal semaphore orders
            // presentation, so no destination stage.
            let masks = transition::terminal_present();
            let to_present = vk::ImageMemoryBarrier2::default()
                .src_stage_mask(masks.src_stage)
                .src_access_mask(masks.src_access)
                .dst_stage_mask(masks.dst_stage)
                .dst_access_mask(masks.dst_access)
                .old_layout(masks.old_layout)
                .new_layout(masks.new_layout)
                .image(image)
                .subresource_range(color_range());
            let barriers = [to_present];
            device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );

            if let Err(code) = device.end_command_buffer(cmd) {
                return Err(self.abort_frame(creation("vkEndCommandBuffer", code)));
            }

            let wait_infos = [vk::SemaphoreSubmitInfo::default()
                .semaphore(image_available)
                .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let cmd_infos = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signal_infos = [vk::SemaphoreSubmitInfo::default()
                .semaphore(finished)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&wait_infos)
                .command_buffer_infos(&cmd_infos)
                .signal_semaphore_infos(&signal_infos);
            if let Err(code) =
                device.queue_submit2(self.shared.queue, &[submit], self.fences[frame])
            {
                self.shared.note_result(code);
                let error = if code == vk::Result::ERROR_DEVICE_LOST {
                    TargetError::DeviceLost
                } else {
                    creation("vkQueueSubmit2", code)
                };
                return Err(self.abort_frame(error));
            }
            // Submitted, so the work executes in queue order - ONLY NOW
            // may kept images remember where this frame leaves them. A
            // recorded frame that never reached the queue must leave no
            // trace: kept images are device-scoped, so even a dormant
            // window target's stale claim would poison an offscreen
            // sibling on the same device.
            walk.settle();
            self.pending[frame] = true;
            // Advance only after a successful submit: a frame that failed
            // to submit left its slot unused, and skipping it would leak a
            // slot per failure.
            self.frame = (self.frame + 1) % FRAMES_IN_FLIGHT;

            let swapchains = [swapchain];
            let indices = [index];
            let wait = [finished];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&wait)
                .swapchains(&swapchains)
                .image_indices(&indices);
            let presented = self
                .swapchain_loader
                .queue_present(self.shared.queue, &present_info);
            match presented {
                Ok(false) if !suboptimal => Ok(PresentOutcome::Presented),
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(PresentOutcome::NeedsResize),
                Err(code) => {
                    self.shared.note_result(code);
                    let error = if code == vk::Result::ERROR_DEVICE_LOST {
                        TargetError::DeviceLost
                    } else {
                        creation("vkQueuePresentKHR", code)
                    };
                    Err(self.abort_frame(error))
                }
            }
        }
    }

    /// Mid-frame failure path: quiesce the GPU, retire the fence, and
    /// tear the chain down so no pending semaphore or fence operation
    /// survives into the next frame. Returns the error it was handed,
    /// for `return Err(self.abort_frame(error))` call sites.
    fn abort_frame(&mut self, error: TargetError) -> TargetError {
        // SAFETY: category 2: device live; best-effort — the target is
        // going dormant regardless.
        let idle = unsafe { self.shared.device.device_wait_idle() };
        // Best effort about *recovering*, not about *reporting*. Every
        // other quiesce in this crate records a lost device on the
        // shared spine, and this one discarded the result entirely — so
        // a device lost while tearing a frame down left the flag clear
        // and nothing afterwards reported it.
        //
        // Handed the outcome unconditionally rather than through a
        // branch: `note_result` ignores every code but the lost-device
        // one, so this records exactly what matters and stays a line
        // that always runs.
        self.shared
            .note_result(idle.err().unwrap_or(vk::Result::SUCCESS));
        // Work has provably ended if the quiesce succeeded OR the device
        // is lost — a lost device terminates execution as finally as an
        // idle one. A failed non-lost quiesce proves nothing, and
        // retained buffer memory then survives until the next successful
        // wait-idle (`resize`'s, which rebirth already requires) or this
        // target's own teardown.
        let quiesced = match idle {
            Ok(()) => true,
            Err(code) => code == vk::Result::ERROR_DEVICE_LOST,
        };
        if quiesced {
            self.retire_fence_after_idle();
            self.destroy_chain();
        } else {
            // No proof the GPU stopped, so nothing it may reference is
            // touched: resetting a pending fence or destroying the
            // chain's semaphores here is exactly the spec violation the
            // first test to drive this corner caught. Park everything.
            self.dormant = true;
        }
        error
    }

    /// After a successful (or best-effort) wait-idle, a pending fence
    /// is signaled: reset it so the unsignaled-when-not-pending
    /// invariant holds.
    fn retire_fence_after_idle(&mut self) {
        // Called only after PROOF that work ended — a successful
        // wait-idle or a lost device. An unproven quiesce parks the
        // target dormant instead, touching nothing: fences stay
        // unreset, flags stay pending, retained memory stays alive.
        // One rule, one place; the failed-quiesce corner is handled by
        // never arriving here.
        for row in &mut self.retained {
            for slot in row {
                *slot = None;
            }
        }
        for state in &mut self.general {
            state.release();
        }
        for slot in 0..FRAMES_IN_FLIGHT {
            if self.pending[slot] {
                // SAFETY: category 2: fence live; nothing outstanding
                // after the caller's quiesce.
                unsafe {
                    let _ = self.shared.device.reset_fences(&[self.fences[slot]]);
                }
                self.pending[slot] = false;
            }
        }
    }

    /// How many frames this target may have in flight at once.
    ///
    /// **Public because a consumer needs it, not for testing.** The
    /// resource model requires the caller to double-buffer any buffer a
    /// live frame may read -- the RHI deliberately owns no scratch -- and
    /// the correct number of copies is exactly this. A consumer that
    /// guesses two while the target runs three writes into memory the GPU
    /// is reading.
    #[must_use]
    pub fn frames_in_flight(&self) -> usize {
        FRAMES_IN_FLIGHT
    }

    /// Which slot the next frame will use, in `0..frames_in_flight()`.
    ///
    /// The other half of what a double-buffering consumer needs: knowing
    /// how many copies to keep is useless without knowing which one this
    /// frame belongs to. Advances after each successful submit.
    ///
    /// # Ordering — read this before writing the copy this names
    ///
    /// **Knowing the slot is not permission to write it yet.** The slot
    /// returned here may still have a submit in flight: its fence is
    /// waited at the *start* of the [`render`](Self::render) that uses
    /// it, and the slot advances at the *end* of the previous one. So
    /// between two calls, the slot this names is generally the one whose
    /// submit has not been waited for — at a depth of two, the first two
    /// frames are clear and every frame after that is not.
    ///
    /// A consumer that writes its copy for this slot between frames is
    /// therefore writing memory the GPU may be reading. **Per-frame data
    /// a draw reads does not go through these accessors at all**: it
    /// rides [`RenderDesc`](crate::RenderDesc) as
    /// [`FrameData`](crate::FrameData), and the target copies it into
    /// the right slot region *after* that slot's fence wait — the one
    /// point where the region is provably not being read. There is no
    /// caller-side write to time correctly, which is the entire design.
    ///
    /// These accessors remain correct for anything that does not race a
    /// submit — choosing which of N caller-owned resources to *create*
    /// or label, or reading back after a frame the caller has otherwise
    /// synchronised.
    #[must_use]
    pub fn frame_slot(&self) -> usize {
        self.frame
    }

    /// Build the swapchain and its per-image resources for `extent`
    /// (clamped to the surface's current limits).
    fn build_chain(&mut self, extent: Extent) -> Result<(), TargetError> {
        let shared = &self.shared;
        // SAFETY: category 2: physical device and surface live.
        let caps = unsafe {
            self.surface_loader
                .get_physical_device_surface_capabilities(shared.physical, self.surface)
        }
        .map_err(|code| creation("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", code))?;

        // The surface dictates the extent when it reports one; the
        // sentinel u32::MAX means "you choose, within bounds".
        let chosen = if caps.current_extent.width == u32::MAX {
            Extent {
                width: extent
                    .width
                    .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: extent
                    .height
                    .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        } else {
            Extent {
                width: caps.current_extent.width,
                height: caps.current_extent.height,
            }
        };
        if chosen.width == 0 || chosen.height == 0 {
            // Surface currently unrenderable (mid-minimize); stay
            // dormant.
            return Ok(());
        }

        let mut image_count = caps.min_image_count.saturating_add(1);
        if caps.max_image_count > 0 {
            image_count = image_count.min(caps.max_image_count);
        }
        // Readable images only once a capture has asked for them, and
        // only where the surface allows the usage.
        let readable = self.capture_usage
            && caps
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::TRANSFER_SRC);
        let usage = if readable {
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
        } else {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        };
        // FIFO is the one mode every surface has; anything else is used
        // only where the surface lists it.
        let (vk_present_mode, present_mode) = self.choose_present_mode();
        let composite = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
        ]
        .into_iter()
        .find(|&flag| caps.supported_composite_alpha.contains(flag))
        .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE);

        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(self.vk_format)
            .image_color_space(self.color_space)
            .image_extent(vk::Extent2D {
                width: chosen.width,
                height: chosen.height,
            })
            .image_array_layers(1)
            .image_usage(usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(composite)
            .present_mode(vk_present_mode)
            .clipped(true);
        // SAFETY: category 2: surface live; info local; callbacks'
        // ledger outlives the swapchain.
        let swapchain = unsafe {
            self.swapchain_loader
                .create_swapchain(&info, Some(&shared.alloc_cbs()))
        }
        .map_err(|code| creation("vkCreateSwapchainKHR", code))?;

        let mut chain = Chain {
            swapchain,
            extent: chosen,
            transform: from_vk_transform(caps.current_transform),
            views: Vec::new(),
            images: Vec::new(),
            image_available: [vk::Semaphore::null(); FRAMES_IN_FLIGHT],
            render_finished: Vec::new(),
            depth: Vec::new(),
        };
        let built = self.populate_chain(&mut chain);
        if let Err(error) = built {
            self.chain = Some(chain);
            self.destroy_chain();
            return Err(error);
        }
        self.chain = Some(chain);
        self.chain_readable = readable;
        self.present_mode = present_mode;
        Ok(())
    }

    /// Fill in the acquire semaphore and per-image views and semaphores
    /// for a fresh swapchain.
    fn populate_chain(&self, chain: &mut Chain) -> Result<(), TargetError> {
        let shared = &self.shared;
        // One per frame slot. Built in a loop rather than as an array
        // expression because each is fallible, and a partial ring must
        // be torn down by `destroy_chain` rather than left half-made:
        // the nulls this started as are what makes that safe, since
        // destroying a null handle is defined as doing nothing.
        for semaphore in &mut chain.image_available {
            // SAFETY: category 2: device live; default info local.
            *semaphore = unsafe {
                shared.device.create_semaphore(
                    &vk::SemaphoreCreateInfo::default(),
                    Some(&shared.alloc_cbs()),
                )
            }
            .map_err(|code| creation("vkCreateSemaphore", code))?;
        }
        // SAFETY: category 2: swapchain live.
        chain.images = unsafe { self.swapchain_loader.get_swapchain_images(chain.swapchain) }
            .map_err(|code| creation("vkGetSwapchainImagesKHR", code))?;
        for &image in &chain.images {
            let view_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(self.vk_format)
                .subresource_range(color_range());
            // SAFETY: category 2: image live (owned by the swapchain).
            let view = unsafe {
                shared
                    .device
                    .create_image_view(&view_info, Some(&shared.alloc_cbs()))
            }
            .map_err(|code| creation("vkCreateImageView", code))?;
            chain.views.push(view);
            // SAFETY: category 2: device live; default info local.
            let semaphore = unsafe {
                shared.device.create_semaphore(
                    &vk::SemaphoreCreateInfo::default(),
                    Some(&shared.alloc_cbs()),
                )
            }
            .map_err(|code| creation("vkCreateSemaphore", code))?;
            chain.render_finished.push(semaphore);
        }
        // One depth image per frame slot, when the adapter offers a
        // format; a partial vector on failure is torn down by
        // `destroy_chain` like every other chain resource.
        if let Some(format) = self.shared.depth_format {
            for _ in 0..FRAMES_IN_FLIGHT {
                chain
                    .depth
                    .push(DepthResources::create(&self.shared, chain.extent, format)?);
            }
        }
        Ok(())
    }

    /// Destroy the chain's semaphores, views, and swapchain. The caller
    /// quiesces the GPU first (resize, `abort_frame`, and Drop all
    /// wait-idle).
    fn destroy_chain(&mut self) {
        let Some(chain) = self.chain.take() else {
            return;
        };
        for depth in &chain.depth {
            depth.destroy(&self.shared);
        }
        // SAFETY: category 2: every handle live and created with these
        // callbacks; the GPU is idle per the caller contract; a null
        // acquire semaphore (populate failed before creating it) is a
        // legal no-op destroy.
        unsafe {
            for view in chain.views {
                self.shared
                    .device
                    .destroy_image_view(view, Some(&self.shared.alloc_cbs()));
            }
            for semaphore in chain.render_finished {
                self.shared
                    .device
                    .destroy_semaphore(semaphore, Some(&self.shared.alloc_cbs()));
            }
            for semaphore in chain.image_available {
                self.shared
                    .device
                    .destroy_semaphore(semaphore, Some(&self.shared.alloc_cbs()));
            }
            self.swapchain_loader
                .destroy_swapchain(chain.swapchain, Some(&self.shared.alloc_cbs()));
        }
    }
}

/// Pick the surface format to present in, preferring BGRA because it is
/// what desktop compositors overwhelmingly report first.
///
/// Pure, and separated from the surface query for that reason: which
/// formats a surface offers is a property of the machine, so testing
/// the CHOICE through a real driver only ever proves what this one
/// machine happens to report. Given the list, the answer is fixed.
impl WindowTarget {
    /// The surface's colour format as a general
    /// [`Format`](crate::Format): what a pipeline drawing to
    /// [`Target::Surface`](crate::Target::Surface) declares. Always one
    /// of the two 8-bit sRGB formats.
    #[must_use]
    pub fn surface_format(&self) -> crate::Format {
        crate::vk::format::Format::from_vk_color(self.vk_format)
            .unwrap_or(crate::vk::format::Format::Bgra8Srgb)
    }

    /// The present mode in effect: the one the current swapchain was
    /// built with.
    #[must_use]
    pub fn present_mode(&self) -> crate::config::PresentMode {
        self.present_mode
    }

    /// Choose how finished frames reach the display, and rebuild the
    /// swapchain with it. A mode the surface does not offer falls back
    /// to [`PresentMode::Vsync`](crate::PresentMode::Vsync), which every
    /// surface has; the mode in effect is returned and kept across later
    /// resizes.
    ///
    /// # Errors
    ///
    /// As [`resize`](Self::resize): the rebuild waits for the GPU.
    pub fn set_present_mode(
        &mut self,
        mode: crate::config::PresentMode,
    ) -> Result<crate::config::PresentMode, TargetError> {
        self.wanted_present_mode = mode;
        if self.chain.is_some() && !self.dormant {
            if self.choose_present_mode().1 != self.present_mode {
                let extent = self.extent();
                self.resize(extent)?;
            }
        } else {
            // No chain to rebuild: the next one is built with the mode.
            self.present_mode = self.choose_present_mode().1;
        }
        Ok(self.present_mode)
    }

    /// The Vulkan present mode for the wanted one, falling back to FIFO
    /// where the surface does not list it (or cannot be asked).
    fn choose_present_mode(&self) -> (vk::PresentModeKHR, crate::config::PresentMode) {
        use crate::config::PresentMode;
        let wanted = match self.wanted_present_mode {
            PresentMode::Mailbox => vk::PresentModeKHR::MAILBOX,
            PresentMode::Immediate => vk::PresentModeKHR::IMMEDIATE,
            // `Vsync`, and any mode added later, until it is mapped here.
            _ => return (vk::PresentModeKHR::FIFO, PresentMode::Vsync),
        };
        // SAFETY: category 2 (ash dispatch): physical device and surface
        // live for the target's whole life.
        let offered = unsafe {
            self.surface_loader
                .get_physical_device_surface_present_modes(self.shared.physical, self.surface)
        };
        if offered.is_ok_and(|modes| modes.contains(&wanted)) {
            (wanted, self.wanted_present_mode)
        } else {
            (vk::PresentModeKHR::FIFO, PresentMode::Vsync)
        }
    }

    /// Record a general [`Frame`](crate::Frame), submit it and present
    /// the surface. The protocol and outcomes are
    /// [`render`](Self::render)'s: `Presented`, or `NeedsResize` when the
    /// surface is stale, minimized or dormant (nothing is drawn then).
    ///
    /// The surface holds nothing at the start of a frame: its first pass
    /// clears it. Per-frame buffers are written into this frame's slot
    /// after that slot's previous frame has provably ended.
    ///
    /// # Errors
    ///
    /// [`TargetError::InvalidFrame`] for a frame that breaks one of its
    /// contracts, refused whole before anything is done with it (see
    /// [`OffscreenTarget::render_frame`](crate::OffscreenTarget::render_frame));
    /// otherwise as [`render`](Self::render).
    pub fn render_frame(
        &mut self,
        frame: &crate::Frame<'_>,
    ) -> Result<PresentOutcome, TargetError> {
        self.general_frame(frame, None)
    }

    /// Render and present `frame` like [`render_frame`](Self::render_frame)
    /// and also return what was rendered: `out` is resized to
    /// `extent().width * extent().height * 4` bytes of tightly packed
    /// RGBA8 rows, top row first, exactly as stored in the surface
    /// (display-encoded sRGB). `out` is left empty when nothing was
    /// rendered — the `NeedsResize` outcomes that return before a frame
    /// is recorded.
    ///
    /// A screenshot path: it waits for the GPU to finish the frame, and
    /// the first call rebuilds the swapchain so its images can be read.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unsupported`] when the surface's images cannot be
    /// read back; otherwise as [`render_frame`](Self::render_frame).
    pub fn render_frame_captured(
        &mut self,
        frame: &crate::Frame<'_>,
        out: &mut Vec<u8>,
    ) -> Result<PresentOutcome, TargetError> {
        out.clear();
        if self.shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        if self.dormant || self.chain.is_none() {
            return Ok(PresentOutcome::NeedsResize);
        }
        if !self.capture_usage {
            // Rebuild once with readable images; `resize` waits for the
            // GPU first.
            self.capture_usage = true;
            let extent = self.extent();
            self.resize(extent)?;
            if self.chain.is_none() {
                return Ok(PresentOutcome::NeedsResize);
            }
        }
        if !self.chain_readable {
            return Err(TargetError::Unsupported {
                what: "this surface cannot be read back",
            });
        }
        self.general_frame(frame, Some(out))
    }

    /// Make the capture buffer at least `bytes` long. Any earlier one is
    /// idle: a captured frame is waited for before its call returns.
    fn ensure_capture(&mut self, bytes: u64) -> Result<(), TargetError> {
        if self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.capacity >= bytes)
        {
            return Ok(());
        }
        self.destroy_capture();
        let shared = &self.shared;
        let device = &shared.device;
        let info = vk::BufferCreateInfo::default()
            .size(bytes)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: category 2 (ash dispatch) for every call below: device,
        // instance and physical device live via the spine; infos are
        // locals; each handle created here is destroyed on the failure
        // paths before returning.
        unsafe {
            let buffer = device
                .create_buffer(&info, Some(&shared.alloc_cbs()))
                .map_err(|code| creation("vkCreateBuffer(capture)", code))?;
            let requirements = device.get_buffer_memory_requirements(buffer);
            let memory_properties = shared
                .instance
                .get_physical_device_memory_properties(shared.physical);
            let memory_type = crate::vk::offscreen::pick_memory_type(
                &memory_properties,
                requirements.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            );
            let Some(memory_type) = memory_type else {
                device.destroy_buffer(buffer, Some(&shared.alloc_cbs()));
                return Err(TargetError::Creation {
                    call: "capture memory type",
                    code: 0,
                });
            };
            let alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type);
            let memory = match device.allocate_memory(&alloc, Some(&shared.alloc_cbs())) {
                Ok(memory) => memory,
                Err(code) => {
                    device.destroy_buffer(buffer, Some(&shared.alloc_cbs()));
                    return Err(creation("vkAllocateMemory(capture)", code));
                }
            };
            let mapped = device.bind_buffer_memory(buffer, memory, 0).and_then(|()| {
                device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            });
            match mapped {
                Ok(mapped) => {
                    self.capture = Some(Capture {
                        buffer,
                        memory,
                        mapped: mapped.cast::<u8>().cast_const(),
                        capacity: bytes,
                    });
                    Ok(())
                }
                Err(code) => {
                    device.destroy_buffer(buffer, Some(&shared.alloc_cbs()));
                    device.free_memory(memory, Some(&shared.alloc_cbs()));
                    Err(creation("vkMapMemory(capture)", code))
                }
            }
        }
    }

    fn destroy_capture(&mut self) {
        if let Some(capture) = self.capture.take() {
            // SAFETY: category 2: both handles were created by
            // `ensure_capture` with these callbacks; no submit references
            // the buffer (a captured frame is waited for before its call
            // returns, and teardown quiesces first); freeing the memory
            // releases the mapping.
            unsafe {
                self.shared
                    .device
                    .destroy_buffer(capture.buffer, Some(&self.shared.alloc_cbs()));
                self.shared
                    .device
                    .free_memory(capture.memory, Some(&self.shared.alloc_cbs()));
            }
        }
    }

    /// The general path's frame: [`render`](Self::render)'s wait,
    /// acquire, submit and present protocol around the shared recorder,
    /// with an optional copy of the finished surface into `capture`.
    fn general_frame(
        &mut self,
        frame_desc: &crate::vk::frame::Frame<'_>,
        capture: Option<&mut Vec<u8>>,
    ) -> Result<PresentOutcome, TargetError> {
        let slot = self.frame;
        let result = self.submit_general_frame(frame_desc, capture);
        self.general[slot].report_upload_error();
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one recorded frame; wait, acquire, record, submit, present read top to bottom"
    )]
    fn submit_general_frame(
        &mut self,
        frame_desc: &crate::vk::frame::Frame<'_>,
        capture: Option<&mut Vec<u8>>,
    ) -> Result<PresentOutcome, TargetError> {
        if self.shared.lost.poisoned() {
            return Err(TargetError::DeviceLost);
        }
        // A dormant target's ring state is frozen mid-flight; only
        // `resize` may thaw it.
        if self.dormant {
            return Ok(PresentOutcome::NeedsResize);
        }
        let frame = self.frame;
        let Some(surface_extent) = self.chain.as_ref().map(|chain| chain.extent) else {
            return Ok(PresentOutcome::NeedsResize);
        };
        // A frame that unwound part-way left its layout claims behind;
        // they never reached the GPU.
        self.general[frame].roll_back();
        // The whole frame is checked before anything is done with it:
        // before the fence wait, the buffer writes and the acquire.
        crate::vk::frame::check_frame(
            &self.shared,
            frame_desc,
            surface_extent,
            self.surface_format(),
            &self.life,
        )
        .map_err(|reason| TargetError::InvalidFrame { reason })?;
        // SAFETY: category 2 (ash dispatch): device and this slot's fence
        // are live and owned by this target.
        unsafe {
            if self.pending[frame] {
                match self.shared.device.wait_for_fences(
                    &[self.fences[frame]],
                    true,
                    FENCE_TIMEOUT_NS,
                ) {
                    Ok(()) => {}
                    Err(vk::Result::TIMEOUT) => {
                        return Err(TargetError::Timeout {
                            call: "vkWaitForFences",
                        });
                    }
                    Err(code) => {
                        self.shared.note_result(code);
                        return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                            TargetError::DeviceLost
                        } else {
                            creation("vkWaitForFences", code)
                        });
                    }
                }
                if let Err(code) = self.shared.device.reset_fences(&[self.fences[frame]]) {
                    return Err(creation("vkResetFences", code));
                }
                self.pending[frame] = false;
            }
        }
        let Some(chain) = self.chain.as_ref() else {
            return Ok(PresentOutcome::NeedsResize);
        };
        let chain_extent = chain.extent;
        let swapchain = chain.swapchain;
        let image_available = chain.image_available[frame];
        // The slot's previous work has provably ended — its fence was
        // waited above, or it never submitted (`pending` false means the
        // fence is unsignaled with nothing outstanding) — so what either
        // path held for it may be released and its regions rewritten.
        for slot in &mut self.retained[frame] {
            *slot = None;
        }
        self.general[frame].release();

        let capture_bytes = u64::from(chain_extent.width) * u64::from(chain_extent.height) * 4;
        if capture.is_some() {
            self.ensure_capture(capture_bytes)?;
        }
        let capture_buffer = self.capture.as_ref().map(|held| (held.buffer, held.mapped));

        let at = crate::vk::frame::FrameSlot {
            slot: frame,
            owner: &self.life,
            stamp: self.shared.next_serial(),
        };
        crate::vk::frame::write_buffers(&self.shared, frame_desc, at, &mut self.general[frame])?;

        // SAFETY: category 2 (ash dispatch) for every call below: all
        // handles live and owned by this target or its chain;
        // single-threaded by the crate contract; every info struct is a
        // local outliving its call. The recorder's contract holds: the
        // command buffer is recording, the surface handles are the
        // acquired image's, and this slot's previous frame ended above.
        unsafe {
            let acquired = self.swapchain_loader.acquire_next_image(
                swapchain,
                FENCE_TIMEOUT_NS,
                image_available,
                vk::Fence::null(),
            );
            let (index, suboptimal) = match acquired {
                Ok(pair) => pair,
                // No semaphore signal is queued on any of these returns,
                // so the chain stays consistent.
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    return Ok(PresentOutcome::NeedsResize);
                }
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    return Err(TargetError::Timeout {
                        call: "vkAcquireNextImageKHR",
                    });
                }
                Err(code) => {
                    self.shared.note_result(code);
                    return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                        TargetError::DeviceLost
                    } else {
                        creation("vkAcquireNextImageKHR", code)
                    });
                }
            };
            // From here to the submit, `image_available` carries a
            // pending signal only the submit retires: any failure tears
            // the chain down through `abort_frame`, never merely returns.
            let image_index = index as usize;
            let handles = self.chain.as_ref().and_then(|chain| {
                Some((
                    *chain.images.get(image_index)?,
                    *chain.views.get(image_index)?,
                    *chain.render_finished.get(image_index)?,
                ))
            });
            let Some((image, view, finished)) = handles else {
                return Err(self.abort_frame(TargetError::Creation {
                    call: "vkAcquireNextImageKHR(index)",
                    code: 0,
                }));
            };
            let cmd = self.cmds[frame];
            if let Err(code) = self
                .shared
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
            {
                return Err(self.abort_frame(creation("vkResetCommandBuffer", code)));
            }
            if let Err(code) = self.shared.device.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            ) {
                return Err(self.abort_frame(creation("vkBeginCommandBuffer", code)));
            }

            let capturing = capture.is_some();
            let surface = crate::vk::frame::SurfaceInfo {
                image,
                view,
                extent: chain_extent,
                format: self.surface_format(),
                final_layout: if capturing {
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                } else {
                    vk::ImageLayout::PRESENT_SRC_KHR
                },
            };
            // The recorder emits every barrier, the surface's included:
            // its first-use transition chains on the colour-output stage,
            // the stage the acquire semaphore wait below is scoped to.
            crate::vk::frame::record(
                &self.shared,
                cmd,
                frame_desc,
                &surface,
                at,
                &mut self.general[frame],
            );
            let device = &self.shared.device;
            if let (true, Some((buffer, _))) = (capturing, capture_buffer) {
                let region = vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(0)
                            .base_array_layer(0)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: chain_extent.width,
                        height: chain_extent.height,
                        depth: 1,
                    });
                device.cmd_copy_image_to_buffer(
                    cmd,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    buffer,
                    &[region],
                );
                let masks = transition::host_readback();
                let buffer_barriers = [vk::BufferMemoryBarrier2::default()
                    .src_stage_mask(masks.src_stage)
                    .src_access_mask(masks.src_access)
                    .dst_stage_mask(masks.dst_stage)
                    .dst_access_mask(masks.dst_access)
                    .buffer(buffer)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)];
                // The copy read the image; presentation follows the
                // signal semaphore, so no destination stage.
                let image_barriers = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .dst_stage_mask(vk::PipelineStageFlags2::NONE)
                    .dst_access_mask(vk::AccessFlags2::NONE)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                    .image(image)
                    .subresource_range(color_range())];
                device.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default()
                        .buffer_memory_barriers(&buffer_barriers)
                        .image_memory_barriers(&image_barriers),
                );
            }

            if let Err(code) = device.end_command_buffer(cmd) {
                self.general[frame].roll_back();
                return Err(self.abort_frame(creation("vkEndCommandBuffer", code)));
            }
            let wait_infos = [vk::SemaphoreSubmitInfo::default()
                .semaphore(image_available)
                .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let cmd_infos = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signal_infos = [vk::SemaphoreSubmitInfo::default()
                .semaphore(finished)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&wait_infos)
                .command_buffer_infos(&cmd_infos)
                .signal_semaphore_infos(&signal_infos);
            if let Err(code) =
                device.queue_submit2(self.shared.queue, &[submit], self.fences[frame])
            {
                self.shared.note_result(code);
                let error = if code == vk::Result::ERROR_DEVICE_LOST {
                    TargetError::DeviceLost
                } else {
                    creation("vkQueueSubmit2", code)
                };
                self.general[frame].roll_back();
                return Err(self.abort_frame(error));
            }
            // Submitted: the layouts this frame claimed are now facts.
            self.general[frame].commit(&self.shared);
            self.pending[frame] = true;
            // Advance only after a successful submit, as `render` does.
            self.frame = (self.frame + 1) % FRAMES_IN_FLIGHT;

            let swapchains = [swapchain];
            let indices = [index];
            let wait = [finished];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&wait)
                .swapchains(&swapchains)
                .image_indices(&indices);
            let presented = self
                .swapchain_loader
                .queue_present(self.shared.queue, &present_info);
            let outcome = match presented {
                Ok(false) if !suboptimal => PresentOutcome::Presented,
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => PresentOutcome::NeedsResize,
                Err(code) => {
                    self.shared.note_result(code);
                    let error = if code == vk::Result::ERROR_DEVICE_LOST {
                        TargetError::DeviceLost
                    } else {
                        creation("vkQueuePresentKHR", code)
                    };
                    return Err(self.abort_frame(error));
                }
            };

            if let (Some(out), Some((_, mapped))) = (capture, capture_buffer) {
                // The frame was submitted whatever the present outcome,
                // so its copy completes: wait for it. The fence stays
                // signaled and `pending` set; the next use of this slot
                // retires both as usual.
                match self.shared.device.wait_for_fences(
                    &[self.fences[frame]],
                    true,
                    FENCE_TIMEOUT_NS,
                ) {
                    Ok(()) => {}
                    Err(vk::Result::TIMEOUT) => {
                        return Err(TargetError::Timeout {
                            call: "vkWaitForFences(capture)",
                        });
                    }
                    Err(code) => {
                        self.shared.note_result(code);
                        return Err(if code == vk::Result::ERROR_DEVICE_LOST {
                            TargetError::DeviceLost
                        } else {
                            creation("vkWaitForFences(capture)", code)
                        });
                    }
                }
                let len = usize::try_from(capture_bytes).unwrap_or(usize::MAX);
                out.resize(len, 0);
                // The buffer was created (or already was) at least
                // `capture_bytes` long by `ensure_capture`; the wait
                // above proved the copy finished and the recorded barrier
                // made it host-visible; `out` is exactly `len` bytes; the
                // regions cannot overlap (device mapping vs host vector).
                core::ptr::copy_nonoverlapping(mapped, out.as_mut_ptr(), len);
                if matches!(
                    self.vk_format,
                    vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM
                ) {
                    for texel in out.as_chunks_mut::<4>().0 {
                        texel.swap(0, 2);
                    }
                }
            }
            Ok(outcome)
        }
    }
}

fn choose_surface_format(
    formats: &[vk::SurfaceFormatKHR],
) -> Option<(vk::SurfaceFormatKHR, TargetFormat)> {
    let chosen = [vk::Format::B8G8R8A8_SRGB, vk::Format::R8G8B8A8_SRGB]
        .into_iter()
        .find_map(|want| {
            formats
                .iter()
                .find(|f| f.format == want && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
        })?;
    let format = match chosen.format {
        vk::Format::R8G8B8A8_SRGB => TargetFormat::Rgba8Srgb,
        _ => TargetFormat::Bgra8Srgb,
    };
    Some((*chosen, format))
}

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .base_mip_level(0)
        .level_count(1)
        .base_array_layer(0)
        .layer_count(1)
}

impl Drop for WindowTarget {
    fn drop(&mut self) {
        // SAFETY: category 2: wait-idle (best-effort) quiesces
        // presentation and submitted work; then reverse creation order,
        // each handle created with these callbacks; the surface goes
        // after the swapchain, the window keep-alive after everything
        // (field drop).
        unsafe {
            // Best-effort quiesce; failure is logged, never a panic
            // — the diag record is the only observable this path has.
            if let Err(code) = self.shared.device.device_wait_idle() {
                renew_diag::error!(
                    target: "renew-rhi",
                    "wait-idle at window-target teardown failed: {code:?}"
                );
            }
        }
        // Teardown releases retained memory unconditionally: this target
        // and its ring die here, and holding memory past the owner that
        // guaranteed its fences would be a leak, not a safety net. The
        // best-effort wait above is the same one every cold teardown
        // path in this crate already accepts.
        self.retire_fence_after_idle();
        // The general path's holds die with the ring too, on the same
        // footing.
        for state in &mut self.general {
            state.release();
        }
        self.destroy_capture();
        self.destroy_chain();
        // SAFETY: as above.
        unsafe {
            for fence in self.fences {
                self.shared
                    .device
                    .destroy_fence(fence, Some(&self.shared.alloc_cbs()));
            }
            self.shared
                .device
                .destroy_command_pool(self.pool, Some(&self.shared.alloc_cbs()));
            self.surface_loader
                .destroy_surface(self.surface, Some(&self.shared.alloc_cbs()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TargetFormat, choose_surface_format};
    /// Every transform a surface can report, mapped.
    ///
    /// The four rotations are the ones a handheld panel produces and
    /// the only ones a renderer can fold; everything else — the
    /// mirrored variants a display wall might report, and the
    /// `INHERIT` a driver uses to say "ask the platform" — reads as
    /// the identity, because telling a caller a fold happened when it
    /// cannot fold is worse than telling it nothing. Two of the four
    /// rotations are unreachable in every lane here, which is exactly
    /// why they are pinned by construction rather than by a surface.
    #[test]
    fn every_reported_transform_maps_to_what_a_renderer_can_fold() {
        use super::from_vk_transform;
        use crate::config::SurfaceTransform;
        use ash::vk::SurfaceTransformFlagsKHR as Vk;

        for (reported, expected) in [
            (Vk::IDENTITY, SurfaceTransform::Identity),
            (Vk::ROTATE_90, SurfaceTransform::Rotate90),
            (Vk::ROTATE_180, SurfaceTransform::Rotate180),
            (Vk::ROTATE_270, SurfaceTransform::Rotate270),
        ] {
            assert_eq!(from_vk_transform(reported), expected, "{reported:?}");
        }

        for unfoldable in [
            Vk::HORIZONTAL_MIRROR,
            Vk::HORIZONTAL_MIRROR_ROTATE_90,
            Vk::HORIZONTAL_MIRROR_ROTATE_180,
            Vk::HORIZONTAL_MIRROR_ROTATE_270,
            Vk::INHERIT,
        ] {
            assert_eq!(
                from_vk_transform(unfoldable),
                SurfaceTransform::Identity,
                "{unfoldable:?} is not foldable and must not be reported as a rotation"
            );
        }
    }

    use ash::vk;

    fn offered(format: vk::Format, color_space: vk::ColorSpaceKHR) -> vk::SurfaceFormatKHR {
        vk::SurfaceFormatKHR {
            format,
            color_space,
        }
    }

    const SRGB: vk::ColorSpaceKHR = vk::ColorSpaceKHR::SRGB_NONLINEAR;

    #[test]
    fn bgra_wins_when_a_surface_offers_both() {
        let formats = [
            offered(vk::Format::R8G8B8A8_SRGB, SRGB),
            offered(vk::Format::B8G8R8A8_SRGB, SRGB),
        ];
        let (chosen, format) = choose_surface_format(&formats).expect("both are acceptable");
        assert_eq!(chosen.format, vk::Format::B8G8R8A8_SRGB);
        assert_eq!(format, TargetFormat::Bgra8Srgb);
    }

    #[test]
    fn rgba_is_taken_when_it_is_the_only_one_offered() {
        // Reachable on real hardware, not on every machine: proving it
        // through a driver would only prove what this machine reports.
        let formats = [
            offered(vk::Format::B8G8R8A8_UNORM, SRGB),
            offered(vk::Format::R8G8B8A8_SRGB, SRGB),
        ];
        let (chosen, format) = choose_surface_format(&formats).expect("rgba is acceptable");
        assert_eq!(chosen.format, vk::Format::R8G8B8A8_SRGB);
        assert_eq!(format, TargetFormat::Rgba8Srgb);
    }

    /// A surface offering only formats that store what was written is
    /// refused rather than accepted and drawn into wrongly.
    ///
    /// **The refusal is the whole fallback story, and it is deliberate.**
    /// The alternative — take the UNORM surface and apply the transfer
    /// function in the shader — needs a second variant of every shader
    /// that reaches a surface, selected at pipeline creation. That is a
    /// permutation mechanism, and building a bespoke one here would mean
    /// writing a path that no machine available to test it can reach:
    /// the only hardware that takes the fallback is hardware without an
    /// sRGB surface, and any machine that can run the check has one.
    ///
    /// An unexercised path is the failure this repository has paid for
    /// most often, so this refuses in terms until the permutation
    /// compiler exists to make the variant cheap and testable.
    #[test]
    fn a_surface_offering_no_srgb_format_is_refused() {
        let formats = [
            offered(vk::Format::B8G8R8A8_UNORM, SRGB),
            offered(vk::Format::R8G8B8A8_UNORM, SRGB),
        ];
        assert!(choose_surface_format(&formats).is_none());
    }

    #[test]
    fn the_colour_space_must_match_too() {
        let formats = [offered(
            vk::Format::B8G8R8A8_UNORM,
            vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT,
        )];
        assert!(
            choose_surface_format(&formats).is_none(),
            "an 8-bit format in the wrong colour space is not acceptable"
        );
    }

    #[test]
    fn a_surface_offering_nothing_acceptable_is_refused() {
        assert!(choose_surface_format(&[]).is_none(), "no formats at all");
        let unusable = [offered(vk::Format::R5G6B5_UNORM_PACK16, SRGB)];
        assert!(
            choose_surface_format(&unusable).is_none(),
            "only formats the engine cannot present in"
        );
    }
}
