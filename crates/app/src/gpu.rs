//! The device and the run's render target, whichever kind this run has.

use renew_rhi::{Color, Device, Extent, OffscreenTarget, Pass, RenderDesc, TargetFormat};
#[cfg(feature = "window")]
use renew_rhi::{PresentOutcome, WindowTarget};

use crate::config::PresentMode;
use crate::error::AppError;

/// What the run draws into.
///
/// A renderer that needs the concrete target matches on this; one that
/// only submits passes calls [`Gpu::render`] and never learns which it
/// was.
#[expect(
    clippy::large_enum_variant,
    reason = "a run holds exactly one target; boxing it would buy an allocation and nothing else"
)]
pub enum Target {
    /// A window's swapchain.
    #[cfg(feature = "window")]
    Window(WindowTarget),
    /// An offscreen image the capture mode reads back.
    Offscreen(OffscreenTarget),
    /// No target right now: the platform took the window's surface away
    /// and has not given one back. Nothing can be drawn; the framework
    /// skips the render stages while this lasts.
    Lost,
}

/// The device and the target. Reached as `ctx.gpu` (`None` in a headless
/// run).
///
/// Both fields are public so a renderer can hold a clone of the device
/// (it is a shared handle) while it borrows the target mutably.
pub struct Gpu {
    /// The GPU context. Cloning it shares the same context.
    pub device: Device,
    /// What this run draws into.
    pub target: Target,
    pub(crate) clear: Color,
    /// Whether anything was submitted to the target this frame.
    pub(crate) drawn: bool,
    /// Whether the swapchain asked to be rebuilt.
    #[cfg(feature = "window")]
    pub(crate) needs_resize: bool,
    pub(crate) frames: u64,
}

impl core::fmt::Debug for Gpu {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Gpu")
            .field("format", &self.format())
            .field("extent", &self.extent())
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl Gpu {
    pub(crate) fn new(device: Device, target: Target, clear: [f32; 4]) -> Self {
        Self {
            device,
            target,
            clear: Color::new(clear[0], clear[1], clear[2], clear[3]),
            drawn: false,
            #[cfg(feature = "window")]
            needs_resize: false,
            frames: 0,
        }
    }

    /// The final target's colour format: build pipelines that draw to
    /// the screen against this. It is stable for the life of a target —
    /// read it again after [`crate::Event::TargetReady`].
    #[must_use]
    pub fn format(&self) -> TargetFormat {
        match &self.target {
            #[cfg(feature = "window")]
            Target::Window(target) => target.format(),
            Target::Offscreen(_) | Target::Lost => TargetFormat::Rgba8Srgb,
        }
    }

    /// The drawable's size in physical pixels; zero while the target is
    /// dormant (a minimised window) or lost.
    #[must_use]
    pub fn extent(&self) -> Extent {
        match &self.target {
            #[cfg(feature = "window")]
            Target::Window(target) => target.extent(),
            Target::Offscreen(target) => target.extent(),
            Target::Lost => Extent {
                width: 0,
                height: 0,
            },
        }
    }

    /// Width over height of the drawable; `1.0` while it has no area.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        let extent = self.extent();
        crate::window::aspect(extent.width, extent.height)
    }

    /// Whether there is something to draw into right now.
    #[must_use]
    pub fn drawable(&self) -> bool {
        let extent = self.extent();
        extent.width > 0 && extent.height > 0
    }

    /// Submit one frame of passes to the run's target.
    ///
    /// `Ok(true)` — drawn (presented, in a window). `Ok(false)` — skipped:
    /// the swapchain is being rebuilt or there is no target; the
    /// framework repairs it and the next frame draws.
    ///
    /// # Errors
    ///
    /// [`AppError::Device`] when the device or the target failed.
    pub fn render(&mut self, desc: &RenderDesc<'_>) -> Result<bool, AppError> {
        match &mut self.target {
            #[cfg(feature = "window")]
            Target::Window(target) => {
                let outcome = target
                    .render(desc)
                    .map_err(|error| AppError::device("rendering to the window", &error))?;
                Ok(self.note_present(outcome))
            }
            Target::Offscreen(target) => {
                target.render(desc).map_err(|error| {
                    AppError::device("rendering to the offscreen target", &error)
                })?;
                self.drawn = true;
                self.frames = self.frames.saturating_add(1);
                Ok(true)
            }
            Target::Lost => Ok(false),
        }
    }

    /// Submit one frame on the rendering crate's general path
    /// (`Frame` → `FramePass` → `Draw`) to the run's target. The two
    /// paths do not mix within one frame; across frames they may.
    ///
    /// `Ok(true)` — drawn. `Ok(false)` — skipped, exactly as
    /// [`Gpu::render`].
    ///
    /// # Errors
    ///
    /// [`AppError::Device`] when the device or the target failed.
    pub fn render_frame(&mut self, frame: &renew_rhi::Frame<'_>) -> Result<bool, AppError> {
        match &mut self.target {
            #[cfg(feature = "window")]
            Target::Window(target) => {
                let outcome = target
                    .render_frame(frame)
                    .map_err(|error| AppError::device("rendering to the window", &error))?;
                Ok(self.note_present(outcome))
            }
            Target::Offscreen(target) => {
                target.render_frame(frame).map_err(|error| {
                    AppError::device("rendering to the offscreen target", &error)
                })?;
                self.note_offscreen_render();
                Ok(true)
            }
            Target::Lost => Ok(false),
        }
    }

    /// The final target's colour format in the general path's
    /// vocabulary: what a `GraphicsPipeline` drawing to the surface
    /// declares.
    #[must_use]
    pub fn surface_format(&self) -> renew_rhi::Format {
        match &self.target {
            #[cfg(feature = "window")]
            Target::Window(target) => target.surface_format(),
            Target::Offscreen(target) => target.surface_format(),
            Target::Lost => renew_rhi::Format::Rgba8Srgb,
        }
    }

    /// How frames reach the screen right now. A target that is not a
    /// window always answers [`PresentMode::Vsync`].
    #[must_use]
    pub fn present_mode(&self) -> PresentMode {
        #[cfg(feature = "window")]
        if let Target::Window(target) = &self.target {
            return from_rhi(target.present_mode());
        }
        PresentMode::Vsync
    }

    /// Change how frames reach the screen — a settings menu's vsync
    /// switch. Returns the mode in effect: a mode the display does not
    /// offer falls back to [`PresentMode::Vsync`]. Does nothing on a
    /// target that is not a window.
    ///
    /// # Errors
    ///
    /// [`AppError::Device`] when the swapchain could not be rebuilt.
    pub fn set_present_mode(&mut self, mode: PresentMode) -> Result<PresentMode, AppError> {
        #[cfg(feature = "window")]
        if let Target::Window(target) = &mut self.target {
            target
                .set_present_mode(to_rhi(mode))
                .map_err(|error| AppError::device("changing the present mode", &error))?;
        }
        let _ = mode;
        Ok(self.present_mode())
    }

    /// Record the outcome of a present the caller made on
    /// [`Gpu::target`] itself — a renderer that owns the call to the
    /// window target reports here so the framework can rebuild the
    /// swapchain and count the frame. Returns whether it was presented.
    #[cfg(feature = "window")]
    pub fn note_present(&mut self, outcome: PresentOutcome) -> bool {
        self.drawn = true;
        match outcome {
            PresentOutcome::Presented => {
                self.frames = self.frames.saturating_add(1);
                true
            }
            PresentOutcome::NeedsResize => {
                self.needs_resize = true;
                false
            }
        }
    }

    /// Record that the caller rendered to an offscreen [`Gpu::target`]
    /// itself.
    pub fn note_offscreen_render(&mut self) {
        self.drawn = true;
        self.frames = self.frames.saturating_add(1);
    }

    /// The colour an untouched frame is cleared to.
    #[must_use]
    pub fn clear_color(&self) -> Color {
        self.clear
    }

    /// Change the colour an untouched frame is cleared to (linear RGBA).
    pub fn set_clear_color(&mut self, rgba: [f32; 4]) {
        self.clear = Color::new(rgba[0], rgba[1], rgba[2], rgba[3]);
    }

    /// Frames drawn to the target so far.
    #[must_use]
    pub fn frames_rendered(&self) -> u64 {
        self.frames
    }

    /// Whether something was submitted to the target this frame.
    #[must_use]
    pub fn drawn_this_frame(&self) -> bool {
        self.drawn
    }

    /// Clear the target to the clear colour: what a frame nobody drew
    /// shows.
    pub(crate) fn clear_frame(&mut self) -> Result<bool, AppError> {
        let color = [renew_rhi::color_attachment(self.clear)];
        let passes = [Pass::new(&color, &[])];
        self.render(&RenderDesc::new(&passes))
    }

    /// Follow the window's size. A zero extent leaves the target dormant.
    #[cfg(feature = "window")]
    pub(crate) fn resize(&mut self, extent: Extent) -> Result<(), AppError> {
        self.needs_resize = false;
        if let Target::Window(target) = &mut self.target {
            target
                .resize(extent)
                .map_err(|error| AppError::device("resizing the window target", &error))?;
        }
        Ok(())
    }

    /// Copy the offscreen target's pixels: tightly packed RGBA8 rows,
    /// top first, display-encoded. Empty for any other target.
    pub(crate) fn read_back(&self, out: &mut Vec<u8>) {
        out.clear();
        if let Target::Offscreen(target) = &self.target {
            out.resize(target.byte_len(), 0);
            target.read_back_into(out);
        }
    }
}

/// The framework's name for the present mode a swapchain reports.
#[cfg(feature = "window")]
fn from_rhi(mode: renew_rhi::PresentMode) -> PresentMode {
    match mode {
        renew_rhi::PresentMode::Immediate => PresentMode::NoVsync,
        renew_rhi::PresentMode::Mailbox => PresentMode::LowLatency,
        _ => PresentMode::Vsync,
    }
}

/// The swapchain's present mode a framework mode asks for.
#[cfg(feature = "window")]
fn to_rhi(mode: PresentMode) -> renew_rhi::PresentMode {
    match mode {
        PresentMode::Vsync => renew_rhi::PresentMode::Vsync,
        PresentMode::NoVsync => renew_rhi::PresentMode::Immediate,
        PresentMode::LowLatency => renew_rhi::PresentMode::Mailbox,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::with_gpu;

    #[cfg(feature = "window")]
    #[test]
    fn each_present_mode_asks_the_swapchain_for_its_own_and_reads_back_as_itself() {
        let pairs = [
            (PresentMode::Vsync, renew_rhi::PresentMode::Vsync),
            (PresentMode::NoVsync, renew_rhi::PresentMode::Immediate),
            (PresentMode::LowLatency, renew_rhi::PresentMode::Mailbox),
        ];
        for (mode, swapchain) in pairs {
            assert_eq!(to_rhi(mode), swapchain);
            assert_eq!(from_rhi(swapchain), mode, "{swapchain:?} reads back");
        }
    }

    #[test]
    fn an_offscreen_target_reports_its_shape_and_clears_to_the_clear_colour() {
        with_gpu(4, 2, [1.0, 0.0, 0.0, 1.0], |mut gpu| {
            assert_eq!((gpu.extent().width, gpu.extent().height), (4, 2));
            assert!((gpu.aspect() - 2.0).abs() < 1e-6);
            assert!(gpu.drawable());
            assert_eq!(gpu.format(), TargetFormat::Rgba8Srgb);
            assert_eq!(gpu.surface_format(), renew_rhi::Format::Rgba8Srgb);
            assert_eq!(gpu.present_mode(), PresentMode::Vsync);
            assert_eq!(
                gpu.set_present_mode(PresentMode::NoVsync).unwrap(),
                PresentMode::Vsync,
                "only a window has a present mode to change"
            );
            assert!(format!("{gpu:?}").contains("Gpu"));
            assert!(!gpu.drawn_this_frame() && gpu.frames_rendered() == 0);

            assert!(gpu.clear_frame().unwrap());
            assert!(gpu.drawn_this_frame());
            assert_eq!(gpu.frames_rendered(), 1);
            let mut pixels = Vec::new();
            gpu.read_back(&mut pixels);
            assert_eq!(pixels.len(), 4 * 2 * 4);
            for pixel in pixels.as_chunks::<4>().0 {
                let reddish = pixel[0] >= 250 && pixel[1] <= 5 && pixel[2] <= 5;
                assert!(reddish, "{pixel:?}");
            }

            gpu.set_clear_color([0.0, 0.0, 1.0, 1.0]);
            assert!((gpu.clear_color().b - 1.0).abs() < f32::EPSILON);
            gpu.clear_frame().unwrap();
            gpu.read_back(&mut pixels);
            assert!(pixels[2] >= 250 && pixels[0] <= 5, "{pixels:?}");
        });
    }

    #[test]
    fn a_frame_on_the_general_path_is_counted_like_any_other() {
        with_gpu(4, 2, [0.0; 4], |mut gpu| {
            let empty = renew_rhi::Frame {
                writes: &[],
                passes: &[],
            };
            let outcome = gpu.render_frame(&empty);
            assert!(matches!(outcome, Ok(true)), "{outcome:?}");
            assert_eq!(gpu.frames_rendered(), 1);
            gpu.drawn = false;
            gpu.note_offscreen_render();
            assert!(gpu.drawn_this_frame());
            assert_eq!(gpu.frames_rendered(), 2);
        });
    }

    #[cfg(feature = "window")]
    #[test]
    fn a_swapchain_asking_to_be_rebuilt_is_remembered_until_the_resize() {
        with_gpu(4, 2, [0.0; 4], |mut gpu| {
            assert!(!gpu.note_present(PresentOutcome::NeedsResize));
            assert!(gpu.needs_resize && gpu.drawn_this_frame());
            assert_eq!(gpu.frames_rendered(), 0);
            gpu.resize(Extent {
                width: 4,
                height: 2,
            })
            .unwrap();
            assert!(!gpu.needs_resize);
            assert!(gpu.note_present(PresentOutcome::Presented));
            assert_eq!(gpu.frames_rendered(), 1);
        });
    }

    #[test]
    fn a_lost_target_draws_nothing_and_has_no_area() {
        with_gpu(4, 2, [0.0; 4], |mut gpu| {
            gpu.target = Target::Lost;
            assert_eq!((gpu.extent().width, gpu.extent().height), (0, 0));
            assert!(!gpu.drawable());
            assert!((gpu.aspect() - 1.0).abs() < f32::EPSILON);
            assert_eq!(gpu.format(), TargetFormat::Rgba8Srgb);
            assert_eq!(gpu.surface_format(), renew_rhi::Format::Rgba8Srgb);
            assert!(!gpu.clear_frame().unwrap());
            let empty = renew_rhi::Frame {
                writes: &[],
                passes: &[],
            };
            assert!(!gpu.render_frame(&empty).unwrap());
            let mut pixels = vec![1, 2, 3];
            gpu.read_back(&mut pixels);
            assert_eq!(pixels.len(), 0);
            assert_eq!(gpu.frames_rendered(), 0);
        });
    }
}
