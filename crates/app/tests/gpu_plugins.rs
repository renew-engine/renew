//! The renderer and canvas plugins, driven through capture and headless
//! runs. Needs a Vulkan device for the capture ones; without one they say
//! so and pass, unless `RENEW_FRAME_STRICT` is set.

#![cfg(all(feature = "render", feature = "canvas"))]

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use renew_app::math::{Color, Mat4, Rect, Vec3};
use renew_app::plugins::{CanvasLayer, CanvasPlugin, RenderExtensions, RenderPlugin};
use renew_app::{App, AppError, Context, Game, RunMode, Stage};
use renew_render::{Frame, Phase, PhaseItems, RenderExtension, Renderer, View, ViewContext};
use renew_rhi::RenderDesc;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("renew-app-gpu-{}-{name}", std::process::id())))
    }
    fn shot(&self) -> PathBuf {
        self.0.join("shot.png")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn capture(scratch: &Scratch, ticks: u64) -> App {
    App::new("gpu-plugins")
        .size(32, 16)
        .shot(scratch.shot())
        .ticks(Some(ticks))
}

/// Whether the run could not start for want of a GPU.
fn no_gpu<T: std::fmt::Debug>(outcome: &Result<T, AppError>) -> bool {
    let missing = matches!(outcome, Err(AppError::Device { .. }));
    if missing {
        assert!(
            std::env::var_os("RENEW_FRAME_STRICT").is_none(),
            "no GPU on a lane that requires one: {outcome:?}"
        );
    }
    missing
}

/// Draws a scene view and a canvas rectangle every frame.
struct Scene {
    drawn: Rc<Cell<u64>>,
}

impl Game for Scene {
    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        let frame = ctx.resources.require_mut::<Frame>()?;
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, Vec3::Y),
            Mat4::perspective(1.0, 2.0, 0.1, 50.0),
        ));
        let layer = ctx.resources.require_mut::<CanvasLayer>()?;
        layer.fill_rect(
            Rect::from_xywh(2.0, 2.0, 10.0, 6.0),
            Color::rgba(1.0, 0.0, 0.0, 1.0),
        );
        Ok(())
    }

    fn shutdown(&mut self, ctx: &mut Context) {
        if let Some(gpu) = &ctx.gpu {
            self.drawn.set(gpu.frames_rendered());
        }
    }
}

/// An extension that counts what the renderer asks of it. `N` makes each
/// instantiation a distinct resource type.
#[derive(Default)]
struct Counting<const N: usize> {
    prepared: u32,
}

impl<const N: usize> RenderExtension for Counting<N> {
    fn prepare(
        &mut self,
        _: &renew_rhi::Device,
        _: &ViewContext,
    ) -> Result<(), renew_render::RenderError> {
        self.prepared += 1;
        Ok(())
    }
    fn contribute(&mut self, _: Phase, _: &ViewContext, _: &mut PhaseItems<'_>) {}
}

fn with_extensions(app: &mut App, count: usize) {
    macro_rules! add {
        ($($n:literal),*) => {$(
            if $n < count {
                app.insert_resource(Counting::<$n>::default());
                app.add_system_at(Stage::Startup, -50, "register", |ctx| {
                    let registry = ctx.resources.require_mut::<RenderExtensions>()?;
                    registry.register::<Counting<$n>>();
                    registry.register::<Counting<$n>>();
                    Ok(())
                });
            }
        )*};
    }
    add!(0, 1, 2, 3, 4, 5);
}

#[test]
fn the_scene_the_canvas_and_every_count_of_extensions_share_one_frame() {
    for count in [0, 1, 2, 3, 4, 6] {
        let scratch = Scratch::new(&format!("ext{count}"));
        let drawn = Rc::new(Cell::new(0));
        let mut app = capture(&scratch, 3)
            .plugin(RenderPlugin::new())
            .plugin(CanvasPlugin);
        with_extensions(&mut app, count);
        let seen = Rc::new(Cell::new(0_usize));
        let out = seen.clone();
        app.add_system(Stage::Last, "audit", move |ctx| {
            let registry = ctx.resources.require::<RenderExtensions>()?;
            // The canvas layer registers itself beside the test's types.
            assert_eq!(registry.len(), count + 1);
            assert!(!registry.is_empty());
            assert!(format!("{registry:?}").contains("registered"));
            // Every extension is back in the map after the submit.
            let prepared = [
                ctx.resources.get::<Counting<0>>().map(|e| e.prepared),
                ctx.resources.get::<Counting<1>>().map(|e| e.prepared),
                ctx.resources.get::<Counting<2>>().map(|e| e.prepared),
                ctx.resources.get::<Counting<3>>().map(|e| e.prepared),
                ctx.resources.get::<Counting<4>>().map(|e| e.prepared),
                ctx.resources.get::<Counting<5>>().map(|e| e.prepared),
            ];
            assert_eq!(prepared.iter().flatten().count(), count);
            if ctx.time.tick() == 3 {
                assert!(prepared.iter().flatten().all(|calls| *calls >= 1));
            }
            out.set(count);
            Ok(())
        });
        let outcome = app.run(Scene {
            drawn: drawn.clone(),
        });
        if no_gpu(&outcome) {
            return;
        }
        let report = outcome.unwrap();
        assert_eq!(report.ticks, 3);
        assert_eq!(seen.get(), count);
        assert_eq!(
            drawn.get(),
            1,
            "a capture draws the final frame, canvas included"
        );
        assert!(scratch.shot().is_file());
    }
}

#[test]
fn a_frame_with_no_views_is_cleared_instead_of_submitted() {
    struct Idle(Rc<Cell<(u64, bool)>>);
    impl Game for Idle {
        fn shutdown(&mut self, ctx: &mut Context) {
            if let Some(gpu) = &ctx.gpu {
                self.0.set((gpu.frames_rendered(), gpu.drawn_this_frame()));
            }
        }
    }
    let scratch = Scratch::new("idle");
    let seen = Rc::new(Cell::new((0, false)));
    let outcome = capture(&scratch, 2)
        .plugin(RenderPlugin::new())
        .run(Idle(seen.clone()));
    if no_gpu(&outcome) {
        return;
    }
    outcome.unwrap();
    assert_eq!(seen.get(), (1, true));
}

#[test]
fn the_canvas_alone_presents_its_own_frame_unless_something_else_already_did() {
    struct Hud {
        also_draw: bool,
        frames: Rc<Cell<u64>>,
    }
    impl Game for Hud {
        fn render(&mut self, ctx: &mut Context, _: f32) -> Result<(), AppError> {
            let layer = ctx.resources.require_mut::<CanvasLayer>()?;
            layer.fill_rect(
                Rect::from_xywh(1.0, 1.0, 8.0, 8.0),
                Color::rgba(0.0, 1.0, 0.0, 1.0),
            );
            assert!(layer.renderer().is_some());
            assert!(format!("{layer:?}").contains("has_renderer"));
            if self.also_draw {
                // Something that knows nothing of the canvas presents first.
                let gpu = ctx.gpu.as_mut().unwrap();
                let color = [renew_rhi::color_attachment(gpu.clear_color())];
                let passes = [renew_rhi::Pass::new(&color, &[])];
                gpu.render(&RenderDesc::new(&passes))?;
            }
            Ok(())
        }
        fn shutdown(&mut self, ctx: &mut Context) {
            if let Some(gpu) = &ctx.gpu {
                self.frames.set(gpu.frames_rendered());
            }
        }
    }
    for also_draw in [false, true] {
        let scratch = Scratch::new(&format!("hud{also_draw}"));
        let frames = Rc::new(Cell::new(0));
        let outcome = capture(&scratch, 3).plugin(CanvasPlugin).run(Hud {
            also_draw,
            frames: frames.clone(),
        });
        if no_gpu(&outcome) {
            return;
        }
        outcome.unwrap();
        assert_eq!(
            frames.get(),
            1,
            "one final frame either way (also_draw: {also_draw})"
        );
    }
}

#[test]
fn without_a_device_neither_plugin_creates_anything() {
    let outcome = App::new("headless-plugins")
        .mode(RunMode::Headless)
        .ticks(Some(3))
        .plugin(RenderPlugin::new())
        .plugin(CanvasPlugin)
        .system(Stage::Last, "audit", |ctx| {
            assert!(!ctx.resources.contains::<Renderer>());
            assert!(ctx.resources.contains::<CanvasLayer>());
            let layer = ctx.resources.require_mut::<CanvasLayer>()?;
            assert!(layer.renderer().is_none());
            Ok(())
        })
        .run(());
    assert_eq!(outcome.unwrap().ticks, 3);
}
