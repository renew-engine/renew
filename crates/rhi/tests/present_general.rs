//! The general frame path on a real window: surface, image and depth
//! passes presented in every present mode the surface offers, a mode
//! switch at runtime, a swapchain rebuild mid-run, a zero-sized surface
//! and back, a captured frame checked pixel by pixel, and a run long
//! enough to wrap the frames in flight many times — all under
//! `Validation::Required`, with zero validation errors asserted.
//!
//! Its own harness, like its siblings: the OS window loop is
//! main-thread-only. The window is small, closes itself after a fixed
//! number of frames, and the run skips where no display or no Vulkan
//! runtime exists.

use renew_platform::window::{
    LoopControl, WindowApp, WindowConfig, WindowError, WindowEvent, WindowRef, run_window_app,
};
use renew_rhi::{
    BindEntry, BindGroup, Buffer, BufferUsage, BufferWrite, Color, ColorTarget, ColorTargetState,
    Compare, DepthStencilState, DepthTarget, Device, DeviceDesc, DeviceError, Draw, DrawList,
    Extent, Format, Frame, FramePass, GraphicsPipeline, GraphicsPipelineDesc, Image, ImageDesc,
    ImageRegion, LayoutEntry, PresentMode, PresentOutcome, SamplerInfo, ScissorRect, Stages,
    Target, TargetError, Validation, WindowTarget, bytes,
};

static FULLSCREEN_VS: &[u8] = include_bytes!("../shaders/gen_fullscreen.vert.spv");
static SAMPLE_FS: &[u8] = include_bytes!("../shaders/gen_sample.frag.spv");
static BLOCK_FS: &[u8] = include_bytes!("../shaders/gen_block.frag.spv");

/// Presented frames before the run ends: twenty times the ring's depth.
const FRAMES_WANTED: u32 = 40;
/// Poll-loop iterations before declaring the run wedged.
const UPDATE_BUDGET: u32 = 40_000;

/// Everything the frame draws with, built once the surface format is
/// known.
struct Fixture {
    sample: GraphicsPipeline,
    block: GraphicsPipeline,
    /// A float image one pass clears and the surface pass samples.
    scene: Image,
    scene_group: BindGroup,
    /// A texture rewritten every frame through the deferred queue.
    dynamic: Image,
    dynamic_group: BindGroup,
    /// A per-frame uniform block: a different colour every frame, so a
    /// frame that read another frame's slot region shows the wrong one.
    block_buffer: Buffer,
    block_group: BindGroup,
    list: DrawList,
}

struct GeneralApp {
    device: Option<Device>,
    target: Option<WindowTarget>,
    fixture: Option<Fixture>,
    /// The caller-owned depth image, recreated at the surface's extent
    /// after every rebuild.
    depth: Option<Image>,
    size: Extent,
    frames: u32,
    updates: u32,
    /// Bit `n` set once the script's step `n` has run.
    steps: u32,
    slots_seen: u32,
    modes: Vec<(PresentMode, PresentMode)>,
    captured: bool,
    skip: Option<String>,
    failure: Option<String>,
}

impl GeneralApp {
    fn new() -> Self {
        Self {
            device: None,
            target: None,
            fixture: None,
            depth: None,
            size: Extent {
                width: 0,
                height: 0,
            },
            frames: 0,
            updates: 0,
            steps: 0,
            slots_seen: 0,
            modes: Vec::new(),
            captured: false,
            skip: None,
            failure: None,
        }
    }

    fn done(&self) -> bool {
        self.skip.is_some() || self.failure.is_some() || self.frames >= FRAMES_WANTED
    }

    /// Run a one-off script step the first time `frames` reaches `at`.
    fn once(&mut self, step: u32, at: u32) -> bool {
        let due = self.frames == at && self.steps & (1 << step) == 0;
        if due {
            self.steps |= 1 << step;
        }
        due
    }

    /// Recreate the depth image at the surface's current extent.
    fn refit_depth(&mut self) -> Result<(), String> {
        let (Some(device), Some(target)) = (&self.device, &self.target) else {
            return Ok(());
        };
        let extent = target.extent();
        self.depth = if extent.width == 0 || extent.height == 0 {
            None
        } else {
            Some(
                device
                    .create_image(&ImageDesc::render_target(Format::Depth32Float, extent))
                    .map_err(|error| format!("depth image: {error}"))?,
            )
        };
        Ok(())
    }

    fn build(device: &Device, surface: Format) -> Result<Fixture, Box<dyn std::error::Error>> {
        let depth = DepthStencilState::new(Format::Depth32Float)
            .compare(Compare::Always)
            .write(false);
        let image_layout =
            device.create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?;
        let uniform =
            device.create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::FRAGMENT)])?;
        let sample = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, SAMPLE_FS)
                .bind_groups(&[&image_layout])
                .push_constants(32)
                .color_targets(&[ColorTargetState::opaque(surface)])
                .depth(depth),
        )?;
        let block = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(FULLSCREEN_VS, BLOCK_FS)
                .bind_groups(&[&uniform])
                .color_targets(&[ColorTargetState::opaque(surface)])
                .depth(depth),
        )?;
        let sampler = device.create_sampler_with(&SamplerInfo::nearest())?;
        let scene = device.create_image(&ImageDesc::render_target(
            Format::Rgba16Float,
            Extent {
                width: 32,
                height: 32,
            },
        ))?;
        let scene_group =
            device.create_bind_group(&image_layout, &[BindEntry::image(0, &scene, &sampler)])?;
        let dynamic = device.create_image(&ImageDesc::texture(
            Format::Rgba8Unorm,
            Extent {
                width: 1,
                height: 1,
            },
        ))?;
        dynamic.write(ImageRegion::level(&dynamic, 0, 0), &[0, 0, 0, 255])?;
        let dynamic_group =
            device.create_bind_group(&image_layout, &[BindEntry::image(0, &dynamic, &sampler)])?;
        let block_buffer = device.create_buffer(16, BufferUsage::PerFrame)?;
        let block_group =
            device.create_bind_group(&uniform, &[BindEntry::uniform(0, &block_buffer, 0, 16)])?;
        Ok(Fixture {
            sample,
            block,
            scene,
            scene_group,
            dynamic,
            dynamic_group,
            block_buffer,
            block_group,
            list: DrawList::new(),
        })
    }

    /// This frame's block colour: red and green alternate, so two frames
    /// in flight never share one.
    fn block_color(frame: u32) -> [f32; 4] {
        if frame.is_multiple_of(2) {
            [1.0, 0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0, 1.0]
        }
    }

    /// Render one general frame — an image pass, then a surface pass
    /// with depth whose three columns show the image, the per-frame
    /// block and the deferred texture — optionally capturing it.
    fn frame(&mut self, capture: Option<&mut Vec<u8>>) -> Result<PresentOutcome, String> {
        let (Some(target), Some(fixture)) = (&mut self.target, &mut self.fixture) else {
            return Err("no target".to_string());
        };
        let extent = target.extent();
        let third = (extent.width / 3).max(1);
        let push = bytes::of_f32(&[1.0f32, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        fixture
            .dynamic
            .write_deferred(
                ImageRegion::level(&fixture.dynamic, 0, 0),
                &[255, 255, 0, 255],
            )
            .map_err(|error| format!("deferred upload: {error}"))?;
        fixture.list.clear();
        fixture.list.push_with(
            Draw::new(&fixture.sample)
                .bind(0, &fixture.scene_group)
                .vertices(0, 3)
                .scissor(ScissorRect::new(0, 0, third, extent.height)),
            push,
        );
        fixture.list.push(
            Draw::new(&fixture.block)
                .bind(0, &fixture.block_group)
                .vertices(0, 3)
                .scissor(ScissorRect::new(third, 0, third, extent.height)),
        );
        fixture.list.push_with(
            Draw::new(&fixture.sample)
                .bind(0, &fixture.dynamic_group)
                .vertices(0, 3)
                .scissor(ScissorRect::new(third * 2, 0, extent.width, extent.height)),
            push,
        );
        let color = Self::block_color(self.frames);
        let black = Color::new(0.0, 0.0, 0.0, 1.0);
        let mut surface_pass =
            FramePass::new(&[ColorTarget::clear(Target::Surface, black)]).draws(&fixture.list);
        if let Some(depth) = &self.depth {
            surface_pass = surface_pass.depth(DepthTarget::clear(depth, 0.0));
        }
        let passes = [
            FramePass::new(&[ColorTarget::clear(
                Target::image(&fixture.scene),
                Color::new(0.0, 0.0, 1.0, 1.0),
            )]),
            surface_pass,
        ];
        let frame = Frame {
            writes: &[BufferWrite::new(
                &fixture.block_buffer,
                0,
                bytes::of_f32(&color),
            )],
            passes: &passes,
        };
        self.slots_seen |= 1 << target.frame_slot();
        match capture {
            Some(out) => target.render_frame_captured(&frame, out),
            None => target.render_frame(&frame),
        }
        .map_err(|error| format!("render_frame: {error}"))
    }

    /// The script, one redraw at a time. Any `Err` fails the run.
    fn redraw(&mut self) -> Result<(), String> {
        if self.target.is_none() {
            return Ok(());
        }
        // A swapchain rebuild in the middle of the run.
        if self.once(0, 6) {
            let size = self.size;
            if let Some(target) = &mut self.target {
                target
                    .resize(size)
                    .map_err(|error| format!("mid-run resize: {error}"))?;
            }
            self.refit_depth()?;
        }
        // A zero-sized surface: nothing is drawn, nothing is an error,
        // and the target comes back.
        if self.once(1, 10) {
            if let Some(target) = &mut self.target {
                target
                    .resize(Extent {
                        width: 0,
                        height: 0,
                    })
                    .map_err(|error| format!("zero resize: {error}"))?;
            }
            self.refit_depth()?;
            if !matches!(self.frame(None)?, PresentOutcome::NeedsResize) {
                return Err("a zero-sized surface presented a frame".to_string());
            }
            let mut pixels = vec![1u8];
            if !matches!(self.frame(Some(&mut pixels))?, PresentOutcome::NeedsResize)
                || !pixels.is_empty()
            {
                return Err("a zero-sized surface captured a frame".to_string());
            }
            let size = self.size;
            if let Some(target) = &mut self.target {
                target
                    .resize(size)
                    .map_err(|error| format!("resize back: {error}"))?;
            }
            self.refit_depth()?;
        }
        // Every present mode in turn, switched while frames are in
        // flight; the mode in effect is whatever the surface grants.
        for (step, at, mode) in [
            (2, 14, PresentMode::Mailbox),
            (3, 20, PresentMode::Immediate),
            (4, 26, PresentMode::Vsync),
        ] {
            if self.once(step, at) {
                let Some(target) = &mut self.target else {
                    continue;
                };
                let granted = target
                    .set_present_mode(mode)
                    .map_err(|error| format!("set_present_mode({mode:?}): {error}"))?;
                if granted != target.present_mode()
                    || (granted != mode && granted != PresentMode::Vsync)
                {
                    return Err(format!("asked for {mode:?}, told {granted:?}"));
                }
                self.modes.push((mode, granted));
                self.refit_depth()?;
            }
        }
        // One captured frame, checked column by column.
        if self.once(5, 32) {
            let mut pixels = Vec::new();
            if matches!(self.frame(Some(&mut pixels))?, PresentOutcome::Presented) {
                self.check_capture(&pixels)?;
                self.captured = true;
                self.frames += 1;
            } else {
                // Not presented: try the capture again on a later frame.
                self.steps &= !(1 << 5);
                self.rebuild()?;
            }
            return Ok(());
        }
        match self.frame(None)? {
            PresentOutcome::Presented => self.frames += 1,
            PresentOutcome::NeedsResize => self.rebuild()?,
        }
        Ok(())
    }

    fn rebuild(&mut self) -> Result<(), String> {
        let size = self.size;
        if let Some(target) = &mut self.target {
            target
                .resize(size)
                .map_err(|error| format!("resize after NeedsResize: {error}"))?;
        }
        self.refit_depth()
    }

    /// The captured frame is the frame that was drawn: the cleared image
    /// on the left, this frame's own block colour in the middle, the
    /// deferred texture on the right.
    fn check_capture(&self, pixels: &[u8]) -> Result<(), String> {
        let Some(target) = &self.target else {
            return Err("no target".to_string());
        };
        let extent = target.extent();
        let expected = extent.width as usize * extent.height as usize * 4;
        if pixels.len() != expected {
            return Err(format!(
                "capture is {} bytes, expected {expected}",
                pixels.len()
            ));
        }
        let third = (extent.width / 3).max(1);
        let block =
            Self::block_color(self.frames).map(|channel| if channel > 0.5 { 255 } else { 0 });
        let row = extent.height / 2;
        for (column, want) in [
            (third / 2, [0, 0, 255, 255]),
            (third + third / 2, block),
            (third * 2 + third / 2, [255, 255, 0, 255]),
        ] {
            let at = ((row * extent.width + column) * 4) as usize;
            let got = &pixels[at..at + 4];
            if got != want {
                return Err(format!(
                    "captured pixel ({column}, {row}) is {got:?}, expected {want:?}"
                ));
            }
        }
        Ok(())
    }
}

impl WindowApp for GeneralApp {
    fn ready(&mut self, window: &WindowRef<'_>) {
        let strict = std::env::var_os("RENEW_GOLDEN").is_some_and(|value| value == "1");
        let device = match Device::new(&DeviceDesc {
            app_name: "renew-present-general",
            validation: Validation::Required,
        }) {
            Ok(device) => device,
            Err(DeviceError::LoaderUnavailable { message }) => {
                self.skip = Some(format!("no Vulkan runtime: {message}"));
                return;
            }
            Err(DeviceError::ValidationUnavailable) if !strict => {
                self.skip = Some("validation layer not installed".to_string());
                return;
            }
            Err(error) => {
                self.failure = Some(format!("device bring-up failed: {error}"));
                return;
            }
        };
        let (width, height) = window.physical_size();
        self.size = Extent { width, height };
        let target = match device.create_window_target(window.native(), self.size) {
            Ok(target) => target,
            Err(TargetError::PresentUnsupported { reason }) => {
                self.skip = Some(format!("cannot present to this surface: {reason}"));
                return;
            }
            Err(error) => {
                self.failure = Some(format!("window target: {error}"));
                return;
            }
        };
        match Self::build(&device, target.surface_format()) {
            Ok(fixture) => self.fixture = Some(fixture),
            Err(error) => {
                self.failure = Some(format!("fixture: {error}"));
                return;
            }
        }
        self.device = Some(device);
        self.target = Some(target);
        if let Err(error) = self.refit_depth() {
            self.failure = Some(error);
        }
    }

    fn event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized { width, height } => {
                self.size = Extent { width, height };
                if let Err(error) = self.rebuild() {
                    self.failure = Some(error);
                }
            }
            WindowEvent::RedrawRequested => {
                if self.done() {
                    return;
                }
                if let Err(error) = self.redraw() {
                    self.failure = Some(error);
                }
            }
            _ => {}
        }
    }

    fn update(&mut self, control: &mut LoopControl) {
        self.updates += 1;
        if self.updates > UPDATE_BUDGET && !self.done() {
            self.failure = Some(format!(
                "wedged: {} frames after {} updates",
                self.frames, self.updates
            ));
        }
        if self.done() {
            control.exit();
        } else {
            control.request_redraw();
        }
    }
}

fn main() {
    let mut app = GeneralApp::new();
    let config = WindowConfig {
        title: "renew present general".to_string(),
        logical_width: 320.0,
        logical_height: 180.0,
        resizable: true,
        ..WindowConfig::default()
    };
    let run = run_window_app(&config, &mut app);
    // Teardown order is free; dropping the target first exercises its
    // own quiesce while everything it retained is still alive.
    drop(app.target.take());
    drop(app.fixture.take());
    drop(app.depth.take());
    let report = app.device.as_ref().map(Device::validation_report);

    match run {
        Ok(()) => {}
        Err(WindowError::LoopUnavailable { message }) => {
            println!("SKIP: window loop unavailable: {message}");
            return;
        }
        Err(error) => {
            eprintln!("FAIL: window loop: {error}");
            std::process::exit(1);
        }
    }
    if let Some(message) = app.skip {
        println!("SKIP: {message}");
        return;
    }
    if let Some(message) = app.failure {
        eprintln!("FAIL: {message}");
        std::process::exit(1);
    }
    if let Some(report) = report
        && report.errors > 0
    {
        eprintln!(
            "FAIL: {} validation errors; first: {:?}",
            report.errors, report.first_messages
        );
        std::process::exit(1);
    }
    assert!(app.frames >= FRAMES_WANTED);
    assert!(app.captured, "the capture step never presented a frame");
    assert_eq!(app.steps, 0b11_1111, "every script step ran");
    assert!(
        app.slots_seen.count_ones() > 1,
        "the frame ring never advanced past one slot ({:#b})",
        app.slots_seen
    );
    println!(
        "OK: presented {} general frames; present modes asked -> granted: {:?}",
        app.frames, app.modes
    );
}
