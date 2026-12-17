//! `render_window` on a real window: a small scene presented for a few
//! dozen frames through a resize, a zero-sized surface and a render target
//! created while no frame could be drawn, under the validation layer, with
//! a material changed every frame and the post chain metering exposure.
//!
//! Opens one small window for a moment and closes it by itself, so it runs
//! only when asked: `RENEW_WINDOW_TESTS=1 cargo test -p renew-render --test
//! window`. Otherwise, and when there is no display, no Vulkan runtime or
//! no validation layer, it skips and says so.
//!
//! The frames it drops come from the zero-sized surface, which returns
//! before anything is composed. A frame dropped by the swapchain *after*
//! it was composed cannot be produced on demand; that path is covered by
//! the renderer's unit tests, which hand the frame to a submission that
//! reports it was not run.

#![allow(
    clippy::cast_precision_loss,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a harness-free test reports through the console and its exit code"
)]

use renew_math::{Mat4, Vec3};
use renew_mesh::MeshData;
use renew_platform::window::{
    LoopControl, WindowApp, WindowConfig, WindowError, WindowEvent, WindowRef, run_window_app,
};
use renew_post::{ExposureMode, PostSettings};
use renew_render::{
    Billboard, DebugDepth, DirectionalLight, Frame, Light, LocalShadows, Material, MaterialHandle,
    MeshHandle, RenderTargetHandle, Renderer, RendererDesc, SpotLight, SunShadows, View,
    ViewTarget,
};
use renew_rhi::{
    Device, DeviceDesc, DeviceError, Extent, PresentOutcome, TargetError, Validation, WindowTarget,
};

const FRAMES_WANTED: u32 = 40;
const UPDATE_BUDGET: u32 = 40_000;

fn floor(half: f32) -> MeshData {
    MeshData {
        positions: vec![
            [-half, 0.0, -half],
            [-half, 0.0, half],
            [half, 0.0, half],
            [half, 0.0, -half],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..MeshData::default()
    }
}

struct Scene {
    renderer: Renderer,
    frame: Frame,
    floor: MeshHandle,
    grey: MaterialHandle,
    monitor: Option<RenderTargetHandle>,
}

struct App {
    device: Option<Device>,
    target: Option<WindowTarget>,
    scene: Option<Scene>,
    size: Extent,
    frames: u32,
    dropped: u32,
    updates: u32,
    steps: u32,
    skip: Option<String>,
    failure: Option<String>,
}

impl App {
    fn done(&self) -> bool {
        self.skip.is_some() || self.failure.is_some() || self.frames >= FRAMES_WANTED
    }

    fn once(&mut self, step: u32, at: u32) -> bool {
        let due = self.frames == at && self.steps & (1 << step) == 0;
        if due {
            self.steps |= 1 << step;
        }
        due
    }

    fn fill(scene: &mut Scene, phase: f32) {
        let frame = &mut scene.frame;
        frame.clear();
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(0.0, 3.0, 8.0), Vec3::new(0.0, 0.5, 0.0), Vec3::Y),
            Mat4::perspective(0.9, 16.0 / 9.0, 0.1, 100.0),
        ));
        frame.sun = Some(DirectionalLight {
            shadows: Some(SunShadows::default()),
            ..DirectionalLight::default()
        });
        frame.draw(scene.floor, scene.grey, Mat4::IDENTITY);
        // A mirrored instance among ordinary ones.
        frame.draw(
            scene.floor,
            scene.grey,
            Mat4::from_translation(Vec3::new(phase.sin(), 1.0, 0.0))
                * Mat4::from_scale(Vec3::new(-0.05, 0.05, 0.05)),
        );
        frame.lights.push(Light::Spot(SpotLight {
            position: Vec3::new(0.0, 4.0, 0.0),
            shadows: Some(LocalShadows::default()),
            ..SpotLight::default()
        }));
        frame.debug.wire_sphere(
            Vec3::new(0.0, 1.0, 0.0),
            1.0,
            [0.0, 1.0, 0.0, 1.0],
            DebugDepth::Tested,
        );
        frame
            .debug
            .cross(Vec3::ZERO, 1.0, [1.0; 4], DebugDepth::Overlay);
        if let Some(monitor) = scene.monitor {
            // A second camera into a render target, shown on a billboard.
            let mut view = View::new(
                Mat4::look_at(Vec3::new(0.0, 10.0, 0.1), Vec3::ZERO, Vec3::Y),
                Mat4::perspective(0.9, 1.0, 0.5, 50.0),
            );
            view.target = ViewTarget::Texture(monitor);
            frame.views.push(view);
            frame.billboards.push(Billboard {
                position: Vec3::new(2.0, 1.5, 0.0),
                size: [1.5, 1.5],
                texture: scene.renderer.render_target_texture(monitor),
                ..Billboard::default()
            });
        }
        let mut post = PostSettings::default();
        post.exposure.mode = ExposureMode::Automatic;
        frame.post = Some(post);
        frame.time = phase;
    }

    fn redraw(&mut self) -> Result<(), String> {
        // Midway: the swapchain is rebuilt, as after a resize.
        if self.once(0, 10) {
            let size = self.size;
            if let Some(target) = &mut self.target {
                target
                    .resize(size)
                    .map_err(|error| format!("resize: {error}"))?;
            }
        }
        // Then no surface at all (a minimised window): the frame is not
        // drawn, and a render target made meanwhile is first used by the
        // next frame that is.
        if self.once(1, 20) {
            if let Some(target) = &mut self.target {
                target
                    .resize(Extent {
                        width: 0,
                        height: 0,
                    })
                    .map_err(|error| format!("resize to nothing: {error}"))?;
            }
            if let Some(scene) = &mut self.scene {
                scene.monitor = Some(
                    scene
                        .renderer
                        .create_render_target(64, 64)
                        .map_err(|error| format!("render target: {error}"))?,
                );
            }
        }
        let (Some(target), Some(scene)) = (&mut self.target, &mut self.scene) else {
            return Ok(());
        };
        let phase = self.frames as f32 * 0.1;
        Self::fill(scene, phase);
        // A material animated every frame: its record rides the frame.
        let shade = 0.4 + 0.3 * phase.sin().abs();
        scene
            .renderer
            .set_material(
                scene.grey,
                &Material {
                    double_sided: true,
                    ..Material::pbr([shade, shade, shade, 1.0], 0.0, 0.8)
                },
            )
            .map_err(|error| format!("set_material: {error}"))?;
        let (outcome, stats) = scene
            .renderer
            .render_window(target, &scene.frame, &mut [])
            .map_err(|error| format!("frame {}: {error}", self.frames))?;
        match outcome {
            PresentOutcome::Presented => {
                if stats.views == 0 || stats.draw_calls == 0 {
                    return Err(format!("frame {} drew nothing: {stats:?}", self.frames));
                }
                self.frames += 1;
            }
            PresentOutcome::NeedsResize => {
                self.dropped += 1;
                let size = self.size;
                target
                    .resize(size)
                    .map_err(|error| format!("resize after NeedsResize: {error}"))?;
            }
        }
        Ok(())
    }
}

impl WindowApp for App {
    fn ready(&mut self, window: &WindowRef<'_>) {
        let device = match Device::new(&DeviceDesc {
            app_name: "renew-render-window",
            validation: Validation::Required,
        }) {
            Ok(device) => device,
            Err(DeviceError::LoaderUnavailable { message }) => {
                self.skip = Some(format!("no Vulkan runtime: {message}"));
                return;
            }
            Err(DeviceError::ValidationUnavailable) => {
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
        let built = (|| -> Result<Scene, Box<dyn std::error::Error>> {
            let mut renderer = Renderer::new(
                &device,
                &RendererDesc {
                    output_format: target.surface_format(),
                    shadow_map_size: 512,
                    local_shadow_size: 128,
                    ..RendererDesc::default()
                },
            )?;
            let floor = renderer.create_mesh(&floor(10.0))?;
            let grey = renderer.create_material(&Material {
                double_sided: true,
                ..Material::pbr([0.6, 0.6, 0.6, 1.0], 0.0, 0.8)
            })?;
            Ok(Scene {
                renderer,
                frame: Frame::new(),
                floor,
                grey,
                monitor: None,
            })
        })();
        match built {
            Ok(scene) => self.scene = Some(scene),
            Err(error) => {
                self.failure = Some(format!("renderer: {error}"));
                return;
            }
        }
        self.device = Some(device);
        self.target = Some(target);
    }

    fn event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized { width, height } => {
                self.size = Extent { width, height };
                if let Some(target) = &mut self.target
                    && let Err(error) = target.resize(self.size)
                {
                    self.failure = Some(format!("resize: {error}"));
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
    if std::env::var_os("RENEW_WINDOW_TESTS").is_none_or(|value| value != "1") {
        println!("SKIP: opens a window; set RENEW_WINDOW_TESTS=1 to run it");
        return;
    }
    let mut app = App {
        device: None,
        target: None,
        scene: None,
        size: Extent {
            width: 0,
            height: 0,
        },
        frames: 0,
        dropped: 0,
        updates: 0,
        steps: 0,
        skip: None,
        failure: None,
    };
    let config = WindowConfig {
        title: "renew render window".to_string(),
        logical_width: 320.0,
        logical_height: 180.0,
        resizable: true,
        ..WindowConfig::default()
    };
    let run = run_window_app(&config, &mut app);
    drop(app.target.take());
    drop(app.scene.take());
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
    if let Some(report) = &report
        && report.errors > 0
    {
        eprintln!(
            "FAIL: {} validation errors; first: {:?}",
            report.errors, report.first_messages
        );
        std::process::exit(1);
    }
    if app.dropped == 0 {
        eprintln!("FAIL: the zero-sized surface never produced a dropped frame");
        std::process::exit(1);
    }
    println!(
        "OK: {} frames presented, {} dropped for a resize, {:?}",
        app.frames, app.dropped, report
    );
}
