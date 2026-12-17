//! The extension point: how other crates (particles, ribbons, a 2D canvas,
//! gizmos) draw into the phases of the same frame.

use renew_math::{Mat4, Vec3};
use renew_rhi::{BufferWrite, Device, Draw, DrawList, ScissorRect, Viewport};

use crate::error::RenderError;

/// A point in a view's frame where extension draws are placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// With the opaque scene: the HDR colour target with the scene's
    /// depth attached; draws may test and write depth.
    Opaque,
    /// After the sky, with the blended scene: the HDR colour target with
    /// depth attached; draws test depth and must not write it.
    Transparent,
    /// After tone mapping, straight onto the view's target: no depth,
    /// display-referred colour.
    Overlay,
}

/// What an extension is told about the view it is drawing into.
#[derive(Clone, Copy, Debug)]
pub struct ViewContext {
    /// World space to view space.
    pub view: Mat4,
    /// View space to clip space.
    pub projection: Mat4,
    /// World space to clip space.
    pub view_projection: Mat4,
    /// View space to world space.
    pub inverse_view: Mat4,
    /// The eye, in world space.
    pub camera_position: Vec3,
    /// Unit vector towards screen right, in world space.
    pub camera_right: Vec3,
    /// Unit vector towards screen up, in world space.
    pub camera_up: Vec3,
    /// Unit vector into the scene, in world space.
    pub camera_forward: Vec3,
    /// Width and height of the whole target, pixels.
    pub target_size: [u32; 2],
    /// The view's rectangle on the target: x, y, width, height in pixels.
    pub viewport: [u32; 4],
    /// The view's layer mask.
    pub layers: u32,
    /// Position of the view in [`Frame::views`](crate::Frame::views).
    pub view_index: u32,
    /// Position of the view in this frame's render order; zero is the
    /// first view rendered, whatever its index.
    pub sequence: u32,
    /// The frame's time, seconds.
    pub time: f32,
    /// Linear multiplier the view applies to scene colour before tone mapping.
    pub exposure: f32,
    /// The direction the frame's sun travels (unit), or zero with no sun.
    pub sun_direction: Vec3,
    /// The sun's colour times its strength, or zero with no sun.
    pub sun_color: [f32; 3],
    /// The frame's ambient light averaged over every direction, times
    /// its intensity: what an extension's own lit surfaces should add.
    pub ambient: [f32; 3],
}

/// The depth image a view's scene passes render into, handed to
/// extensions that sample it.
///
/// The transparent phase's pass attaches this image read-only, so a
/// pipeline drawing there may bind it as a sampled image as well (depth is
/// reversed: zero is the far plane) — a particle fading out where it meets
/// a wall, a water surface thinning at the shore.
#[derive(Clone, Copy, Debug)]
pub struct SceneDepth<'a> {
    /// The depth image, [`Renderer::DEPTH_FORMAT`](crate::Renderer::DEPTH_FORMAT).
    pub image: &'a renew_rhi::Image,
    /// Its size, the size of the whole target.
    pub extent: renew_rhi::Extent,
    /// Which target the view renders to.
    pub target: crate::frame::ViewTarget,
    /// A number that identifies this image among every scene depth image
    /// the renderer has made: it differs between targets and changes when
    /// a target's image is replaced (a resize). A bind group built for one
    /// generation is valid exactly while views report that generation.
    pub generation: u32,
}

/// Consecutive billboard records drawn with one texture and blend mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BillboardRun {
    /// The view the run is drawn in (a slot in the frame's view list).
    pub view: u16,
    /// Position in `Frame::billboards` of the run's first billboard,
    /// which names its texture, sampler and blend mode.
    pub first_billboard: u32,
    /// The run's first record in the billboard stream.
    pub first_record: u32,
    /// How many records the run holds.
    pub count: u32,
}

/// A transparent draw waiting to be ordered by depth.
pub(crate) struct QueuedDraw {
    /// Distance along the view direction, metres.
    pub depth: f32,
    /// Ordering nudge; larger draws later.
    pub bias: i16,
    /// The draw, or `None` for a billboard run that is built when the
    /// queue is flushed.
    pub draw: Option<Draw>,
    /// A run of the renderer's own billboards, merged with its neighbours
    /// in the queue when they share a texture, sampler and blend mode.
    pub run: Option<BillboardRun>,
    /// Its push-constant bytes.
    pub push: [u8; 128],
    /// How many of those bytes are used.
    pub push_len: u8,
    /// Position in the queue, to keep equal depths in push order.
    pub sequence: u32,
}

/// Where an extension puts its draws for one phase of one view.
pub struct PhaseItems<'a> {
    pub(crate) list: &'a mut DrawList,
    pub(crate) sorted: Option<&'a mut Vec<QueuedDraw>>,
    pub(crate) viewport: Viewport,
    pub(crate) scissor: ScissorRect,
    pub(crate) count: &'a mut u32,
}

impl PhaseItems<'_> {
    /// Adds a draw after the renderer's own draws of this phase, in the
    /// order pushed. The view's viewport and scissor are applied to it.
    pub fn push(&mut self, draw: Draw) {
        *self.count += 1;
        self.list
            .push(draw.viewport(self.viewport).scissor(self.scissor));
    }

    /// As [`push`](Self::push), with the push-constant bytes the draw's
    /// pipeline declares.
    pub fn push_with(&mut self, draw: Draw, push_constants: &[u8]) {
        *self.count += 1;
        self.list.push_with(
            draw.viewport(self.viewport).scissor(self.scissor),
            push_constants,
        );
    }

    /// Adds a blended draw ordered against the scene's own transparent
    /// surfaces by `view_depth` (metres along the view direction; farther
    /// draws first). Outside the transparent phase it behaves like
    /// [`push_with`](Self::push_with). At most 128 push-constant bytes.
    pub fn push_sorted(&mut self, view_depth: f32, draw: Draw, push_constants: &[u8]) {
        let draw = draw.viewport(self.viewport).scissor(self.scissor);
        *self.count += 1;
        match self.sorted.as_deref_mut() {
            Some(queue) if push_constants.len() <= 128 => {
                let mut push = [0_u8; 128];
                push[..push_constants.len()].copy_from_slice(push_constants);
                queue.push(QueuedDraw {
                    depth: view_depth,
                    bias: 0,
                    draw: Some(draw),
                    run: None,
                    push,
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "checked to be at most 128 above"
                    )]
                    push_len: push_constants.len() as u8,
                    sequence: 0,
                });
            }
            _ if push_constants.is_empty() => self.list.push(draw),
            _ => self.list.push_with(draw, push_constants),
        }
    }

    /// The view's rectangle on the target, as the draws will be given it.
    #[must_use]
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }
}

/// Where an extension lists the per-frame buffer contents its draws read.
pub struct FrameWrites<'w, 'a> {
    pub(crate) writes: &'w mut Vec<BufferWrite<'a>>,
}

impl<'a> FrameWrites<'_, 'a> {
    /// Adds one buffer's bytes for this frame.
    pub fn push(&mut self, write: BufferWrite<'a>) {
        self.writes.push(write);
    }
}

/// Something that draws into a renderer's frame with its own pipelines.
///
/// For every view, in view order, the renderer calls
/// [`prepare`](Self::prepare) once and then [`contribute`](Self::contribute)
/// once per [`Phase`]. After every view has been visited it calls
/// [`writes`](Self::writes) once, then submits the frame.
///
/// A window frame can still be dropped after all of that: the swapchain
/// may turn stale between composing the frame and acquiring an image, and
/// then nothing the frame recorded runs. The renderer then calls
/// [`frame_dropped`](Self::frame_dropped); an extension that advanced its
/// own state for the frame (a history it reads back next frame, a
/// ping-pong parity) undoes or forgets it there.
///
/// Pipelines an extension uses must target
/// [`Renderer::phase_format`](crate::Renderer::phase_format) for the phase
/// and, for the opaque and transparent phases, a depth state over
/// [`Renderer::DEPTH_FORMAT`](crate::Renderer::DEPTH_FORMAT) (reversed
/// depth: compare greater-or-equal).
pub trait RenderExtension {
    /// Called once per view, just before [`prepare`](Self::prepare), with
    /// the depth image the view's scene is rendered into. Only draws in
    /// the transparent phase may sample it.
    ///
    /// # Errors
    ///
    /// Whatever the extension's own resource creation reports; the frame
    /// is abandoned.
    fn scene_depth(&mut self, device: &Device, depth: &SceneDepth<'_>) -> Result<(), RenderError> {
        let _ = (device, depth);
        Ok(())
    }

    /// Called once per view, before any device draw of that view is
    /// built and before the view's first [`contribute`](Self::contribute):
    /// build or upload what this view needs (sort particles towards the
    /// camera, fill instance streams). The renderer has already culled
    /// and planned its own draws for every view by then, so nothing an
    /// extension does here changes what the renderer draws.
    ///
    /// # Errors
    ///
    /// Whatever the extension's own resource creation reports; the frame
    /// is abandoned.
    fn prepare(&mut self, device: &Device, view: &ViewContext) -> Result<(), RenderError> {
        let _ = (device, view);
        Ok(())
    }

    /// Called once per view and phase: push the draws that belong there.
    fn contribute(&mut self, phase: Phase, view: &ViewContext, out: &mut PhaseItems<'_>);

    /// Called once per frame after every view: list the bytes of every
    /// per-frame buffer the pushed draws read.
    fn writes<'a>(&'a self, out: &mut FrameWrites<'_, 'a>) {
        let _ = out;
    }

    /// Called when the frame never ran: a window frame dropped at acquire
    /// after it was composed, a frame the device refused, or one abandoned
    /// on an error (then possibly before every view was visited). Nothing
    /// this frame's draws would have written exists, so state that expects
    /// to read it next frame must be reset.
    fn frame_dropped(&mut self) {}

    /// Called once per frame after every view: a whole draw list to run
    /// as one more pass over the output target, after the renderer's own
    /// overlay — a 2D canvas or a HUD composed elsewhere. Its draws
    /// target [`Renderer::phase_format`](crate::Renderer::phase_format)
    /// of [`Phase::Overlay`] with no depth, and keep whatever viewport
    /// and scissor they were built with.
    fn overlay_pass(&self) -> Option<&DrawList> {
        None
    }
}

/// A draw list built elsewhere, run as one more pass over the output
/// target after the scene has been resolved and the renderer's own
/// overlay drawn: the way a 2D canvas or HUD shares the scene's frame.
///
/// ```ignore
/// let mut hud = OverlayPass::new(&canvas_draws, &canvas_writes);
/// renderer.render_window(&mut target, &frame, &mut [&mut hud])?;
/// ```
#[derive(Clone, Copy)]
pub struct OverlayPass<'l> {
    list: &'l DrawList,
    writes: &'l [BufferWrite<'l>],
}

impl<'l> OverlayPass<'l> {
    /// Wraps `list` and the per-frame buffer contents its draws read.
    #[must_use]
    pub const fn new(list: &'l DrawList, writes: &'l [BufferWrite<'l>]) -> Self {
        Self { list, writes }
    }
}

impl core::fmt::Debug for OverlayPass<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OverlayPass")
            .field("draws", &self.list.len())
            .field("writes", &self.writes.len())
            .finish()
    }
}

impl RenderExtension for OverlayPass<'_> {
    fn contribute(&mut self, _phase: Phase, _view: &ViewContext, _out: &mut PhaseItems<'_>) {}

    fn writes<'a>(&'a self, out: &mut FrameWrites<'_, 'a>) {
        for write in self.writes {
            out.push(*write);
        }
    }

    fn overlay_pass(&self) -> Option<&DrawList> {
        Some(self.list)
    }
}
