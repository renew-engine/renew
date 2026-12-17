//! The 2D vector drawing layer, composed into the frame.

use core::cell::Cell;
use core::ops::{Deref, DerefMut};

use renew_canvas::{Canvas, CanvasRenderer};
use renew_math::Vec2;
use renew_rhi::{ColorTarget, DrawList, Frame, FramePass, Target};

use crate::app::App;
use crate::context::Context;
use crate::error::AppError;
use crate::plugin::{Plugin, Stage};

/// The canvas a game draws its 2D on, and the device half that shows
/// it. A resource: `ctx.resources.require_mut::<CanvasLayer>()?`.
///
/// It dereferences to `renew_canvas::Canvas`, so drawing is
/// `layer.fill_rect(..)`, `layer.text(..)`. The canvas is in logical
/// pixels, origin top-left, and is begun for you every frame at the
/// window's logical size and scale factor.
pub struct CanvasLayer {
    /// The frame's recorded drawing.
    pub canvas: Canvas,
    /// The device half; `None` in a headless run, where the canvas
    /// still records (layout and hit-testing work) and nothing is shown.
    renderer: Option<CanvasRenderer>,
    draws: DrawList,
    /// This frame's recording has been turned into draws.
    prepared: bool,
    /// Another renderer took those draws into its own frame.
    composed: Cell<bool>,
}

impl core::fmt::Debug for CanvasLayer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CanvasLayer")
            .field("has_renderer", &self.renderer.is_some())
            .field("draws", &self.draws.len())
            .finish_non_exhaustive()
    }
}

impl CanvasLayer {
    /// The device half, for creating and updating images. `None` in a
    /// headless run.
    pub fn renderer(&mut self) -> Option<&mut CanvasRenderer> {
        self.renderer.as_mut()
    }
}

impl Deref for CanvasLayer {
    type Target = Canvas;

    fn deref(&self) -> &Canvas {
        &self.canvas
    }
}

impl DerefMut for CanvasLayer {
    fn deref_mut(&mut self) -> &mut Canvas {
        &mut self.canvas
    }
}

/// Puts a [`CanvasLayer`] in the resources, begins it every frame, and
/// draws it.
///
/// - `Startup` creates the layer (and its renderer, when there is a
///   device).
/// - `First` begins the canvas at the window's logical size and scale.
/// - The game draws on it in `update` or `render`.
/// - `PostRender` shows it.
///
/// **Alone, the canvas is the frame**: one pass over the target, cleared
/// to the run's clear colour — a 2D game, a tool, a menu.
///
/// **With the scene renderer plugin (feature `render`), the canvas is
/// laid over the scene** in the same presented frame: the layer is
/// registered as one of the renderer's extensions and drawn after its
/// post chain, so a heads-up display is sharp and untouched by tone
/// mapping. Nothing has to be configured; adding both plugins is enough.
///
/// A frame the game presented itself through `ctx.gpu` cannot take a
/// canvas on top — a target is presented once per frame. The canvas is
/// then skipped and a warning logged once.
#[derive(Debug, Clone, Copy, Default)]
pub struct CanvasPlugin;

/// Turn the frame's recording into draws, once.
fn prepare(ctx: &mut Context) -> Result<(), AppError> {
    let Context { resources, gpu, .. } = ctx;
    let (Some(gpu), Some(layer)) = (gpu.as_ref(), resources.get_mut::<CanvasLayer>()) else {
        return Ok(());
    };
    let CanvasLayer {
        canvas,
        renderer: Some(renderer),
        draws,
        prepared,
        composed,
    } = layer
    else {
        return Ok(());
    };
    renderer
        .prepare(&gpu.device, canvas)
        .map_err(|error| AppError::game("preparing the canvas", error))?;
    draws.clear();
    renderer.draws(canvas, draws);
    *prepared = true;
    composed.set(false);
    Ok(())
}

/// Present the canvas as the frame, unless another renderer already
/// carried it.
fn show(ctx: &mut Context, warned: &mut bool) -> Result<(), AppError> {
    let Context { resources, gpu, .. } = ctx;
    let (Some(gpu), Some(layer)) = (gpu.as_mut(), resources.get_mut::<CanvasLayer>()) else {
        return Ok(());
    };
    let CanvasLayer {
        canvas,
        renderer: Some(renderer),
        draws,
        prepared,
        composed,
    } = layer
    else {
        return Ok(());
    };
    if !core::mem::take(prepared) {
        return Ok(());
    }
    if gpu.drawn_this_frame() {
        if !composed.get() && !*warned {
            *warned = true;
            renew_diag::warn!(
                target: "renew-app",
                "the canvas was not shown: the frame was already presented by something \
                 that does not take the canvas into its own frame"
            );
        }
        return Ok(());
    }
    let writes = renderer.writes(canvas);
    let color = [ColorTarget::clear(Target::Surface, gpu.clear_color())];
    let passes = [FramePass::new(&color).draws(draws)];
    gpu.render_frame(&Frame {
        writes: &writes,
        passes: &passes,
    })?;
    Ok(())
}

/// The layer as one more pass of the scene renderer's frame.
#[cfg(feature = "render")]
impl renew_render::RenderExtension for CanvasLayer {
    fn contribute(
        &mut self,
        _phase: renew_render::Phase,
        _view: &renew_render::ViewContext,
        _out: &mut renew_render::PhaseItems<'_>,
    ) {
    }

    fn writes<'a>(&'a self, out: &mut renew_render::FrameWrites<'_, 'a>) {
        if let (true, Some(renderer)) = (self.prepared, &self.renderer) {
            for write in renderer.writes(&self.canvas) {
                out.push(write);
            }
        }
    }

    fn overlay_pass(&self) -> Option<&DrawList> {
        if !self.prepared || self.renderer.is_none() {
            return None;
        }
        self.composed.set(true);
        Some(&self.draws)
    }
}

impl Plugin for CanvasPlugin {
    fn name(&self) -> &'static str {
        "CanvasPlugin"
    }

    fn build(&self, app: &mut App) {
        app.add_system_at(Stage::Startup, -90, "canvas: start", |ctx| {
            let renderer = match &ctx.gpu {
                Some(gpu) => Some(
                    CanvasRenderer::new(&gpu.device, gpu.surface_format())
                        .map_err(|error| AppError::game("creating the canvas renderer", error))?,
                ),
                None => None,
            };
            let mut layer = CanvasLayer {
                canvas: Canvas::new(),
                renderer,
                draws: DrawList::new(),
                prepared: false,
                composed: Cell::new(false),
            };
            // Begun here too, so the game's constructor can already
            // measure and draw.
            let [width, height] = ctx.window.logical_size();
            layer
                .canvas
                .begin_frame(Vec2::new(width, height), ctx.window.scale_factor());
            ctx.resources.insert(layer);
            // With the scene renderer present, the canvas rides in its
            // frame instead of presenting one of its own.
            #[cfg(feature = "render")]
            if let Some(extensions) = ctx.resources.get_mut::<crate::plugins::RenderExtensions>() {
                extensions.register::<CanvasLayer>();
            }
            Ok(())
        });
        app.add_system_at(Stage::First, i32::MIN, "canvas: begin", |ctx| {
            let [width, height] = ctx.window.logical_size();
            let scale = ctx.window.scale_factor();
            if let Some(layer) = ctx.resources.get_mut::<CanvasLayer>() {
                layer.canvas.begin_frame(Vec2::new(width, height), scale);
            }
            Ok(())
        });
        // Before the scene renderer's submit, which may carry the draws.
        app.add_system_at(Stage::PostRender, -100, "canvas: prepare", prepare);
        let mut warned = false;
        // After it: whatever it did not carry is shown here.
        app.add_system_at(Stage::PostRender, 100, "canvas: show", move |ctx| {
            show(ctx, &mut warned)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunMode;
    use crate::gpu::Gpu;
    use crate::runner::Runner;

    fn start(app: App, gpu: Option<Gpu>) -> Runner<()> {
        let mut runner = app.into_runner(|_| Ok(())).unwrap();
        runner.ctx.gpu = gpu;
        runner.startup().unwrap();
        runner
    }

    fn canvas_only(gpu: Option<Gpu>) -> Runner<()> {
        start(
            App::new("canvas-unit")
                .mode(RunMode::Headless)
                .plugin(CanvasPlugin),
            gpu,
        )
    }

    fn layer(runner: &mut Runner<()>) -> &mut CanvasLayer {
        runner.ctx.resources.get_mut::<CanvasLayer>().unwrap()
    }

    fn frames(runner: &Runner<()>) -> u64 {
        runner.ctx.gpu.as_ref().map_or(0, Gpu::frames_rendered)
    }

    #[test]
    fn without_a_device_the_canvas_records_and_shows_nothing() {
        let mut runner = canvas_only(None);
        let mut warned = false;
        prepare(&mut runner.ctx).unwrap();
        show(&mut runner.ctx, &mut warned).unwrap();
        assert!(!layer(&mut runner).prepared);
        assert!(layer(&mut runner).renderer().is_none());
    }

    #[test]
    fn a_run_whose_game_removed_the_layer_goes_on_without_it() {
        let mut runner = canvas_only(None);
        runner.ctx.resources.remove::<CanvasLayer>();
        let pacing = runner.begin_frame();
        runner.update_phase(pacing).unwrap();
        runner.finish_frame().unwrap();
        assert_eq!(runner.ctx.time.frame(), 1);
        assert!(!runner.ctx.resources.contains::<CanvasLayer>());
    }

    #[test]
    fn a_frame_is_shown_only_once_its_recording_was_prepared() {
        crate::testing::with_gpu(16, 8, [0.0; 4], |gpu| {
            let mut runner = canvas_only(Some(gpu));
            let mut warned = false;
            show(&mut runner.ctx, &mut warned).unwrap();
            assert_eq!(frames(&runner), 0, "nothing prepared, nothing shown");
            prepare(&mut runner.ctx).unwrap();
            show(&mut runner.ctx, &mut warned).unwrap();
            assert_eq!(frames(&runner), 1);
            // A layer that lost its device half is passed over.
            layer(&mut runner).renderer = None;
            prepare(&mut runner.ctx).unwrap();
            show(&mut runner.ctx, &mut warned).unwrap();
            assert_eq!(frames(&runner), 1);
            assert!(!warned);
        });
    }

    #[cfg(feature = "render")]
    #[test]
    fn a_layer_with_no_device_half_rides_the_scene_frame_without_adding_to_it() {
        use renew_math::{Mat4, Vec3};
        crate::testing::with_gpu(16, 8, [0.0; 4], |gpu| {
            let app = App::new("canvas-unit")
                .mode(RunMode::Headless)
                .plugin(crate::plugins::RenderPlugin::new())
                .plugin(CanvasPlugin)
                .system(Stage::Render, "look", |ctx| {
                    let frame = ctx.resources.require_mut::<renew_render::Frame>()?;
                    frame.views.push(renew_render::View::new(
                        Mat4::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, Vec3::Y),
                        Mat4::perspective(1.0, 2.0, 0.1, 50.0),
                    ));
                    Ok(())
                });
            let mut runner = start(app, Some(gpu));
            layer(&mut runner).renderer = None;
            let pacing = runner.begin_frame();
            runner.update_phase(pacing).unwrap();
            // The scene renderer's own frame, with the layer in it.
            assert!(runner.render_phase().unwrap());
            assert_eq!(frames(&runner), 1);
            assert!(!layer(&mut runner).prepared);
            assert!(!layer(&mut runner).composed.get());
        });
    }
}
