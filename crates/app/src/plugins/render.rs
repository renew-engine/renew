//! The scene renderer, composed into the frame.

use core::any::{Any, TypeId};

use renew_render::{Frame, RenderExtension, Renderer, RendererDesc};

use crate::app::App;
use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;
use crate::gpu::{Gpu, Target};
use crate::plugin::{Plugin, Stage};
use crate::resources::Resources;

/// Puts a `renew_render::Renderer` and the `renew_render::Frame` it
/// draws in the resources, and submits that frame once per drawn frame.
///
/// - `Startup` creates the renderer for the run's target (its
///   `output_format` is always the target's own) and an empty frame.
///   Nothing is created in a headless run.
/// - `PreRender` clears the frame and stamps its `time` and `dt`.
/// - The game fills it in `render`: views, draws, lights, environment —
///   `ctx.resources.require_mut::<Frame>()?`.
/// - `PostRender` submits it to `ctx.gpu.target`, in a window or
///   offscreen alike. A frame with no views is not submitted, and the
///   framework clears the target instead.
///
/// Meshes, textures and materials are created through the renderer
/// (`ctx.resources.require_mut::<Renderer>()?`) from the game's
/// constructor on.
///
/// Other drawing that belongs in the same frame — particles, ribbons,
/// overlays — is a `renew_render::RenderExtension` kept as a resource
/// and registered with [`RenderExtensions::register`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderPlugin {
    desc: RendererDesc,
}

impl RenderPlugin {
    /// The renderer's default sizes and limits.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sizes and limits for the renderer. The output format is replaced
    /// by the run's target format.
    #[must_use]
    pub fn desc(mut self, desc: RendererDesc) -> Self {
        self.desc = desc;
        self
    }
}

/// Lend a boxed resource as an extension, when it is one.
type AsExtension = for<'a> fn(&'a mut (dyn Any + 'static)) -> Option<&'a mut dyn RenderExtension>;
/// An extension resource while it is out of the map: its type, how to
/// lend it, and the box it lives in.
type Taken = (TypeId, AsExtension, Box<dyn Any>);

/// The resources that draw into the scene renderer's frame.
///
/// An extension is an ordinary resource whose type implements
/// `renew_render::RenderExtension`; registering the type here makes the
/// submit pass it to the renderer, in registration order. Because it
/// stays a resource, the game and other systems keep using it by type.
#[derive(Default)]
pub struct RenderExtensions {
    slots: Vec<(TypeId, AsExtension)>,
}

impl core::fmt::Debug for RenderExtensions {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RenderExtensions")
            .field("registered", &self.slots.len())
            .finish()
    }
}

impl RenderExtensions {
    /// Register resource type `T` as an extension. Registering a type
    /// twice changes nothing. A registered type with no value in the
    /// resources at submit time is skipped.
    pub fn register<T: RenderExtension + 'static>(&mut self) {
        let id = TypeId::of::<T>();
        if self.slots.iter().any(|(known, _)| *known == id) {
            return;
        }
        self.slots.push((id, |boxed| {
            boxed
                .downcast_mut::<T>()
                .map(|extension| extension as &mut dyn RenderExtension)
        }));
    }

    /// How many extension types are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether no extension type is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Render `frame` to whichever target the run has.
fn submit(
    gpu: &mut Gpu,
    renderer: &mut Renderer,
    frame: &Frame,
    extensions: &mut [&mut dyn RenderExtension],
) -> Result<(), AppError> {
    let failed = |error| AppError::game("rendering the scene", error);
    match &mut gpu.target {
        #[cfg(feature = "window")]
        Target::Window(target) => {
            let (outcome, _stats) = renderer
                .render_window(target, frame, extensions)
                .map_err(failed)?;
            gpu.note_present(outcome);
        }
        Target::Offscreen(target) => {
            renderer
                .render_offscreen(target, frame, extensions)
                .map_err(failed)?;
            gpu.note_offscreen_render();
        }
        Target::Lost => {}
    }
    Ok(())
}

/// Take the registered extension resources out of the map, box and all.
fn take_extensions(resources: &mut Resources, taken: &mut Vec<Taken>) {
    let mut index = 0;
    // The registry is read again for each slot, so no borrow of the map
    // is held while a box leaves it.
    while let Some((id, lend)) = resources
        .get::<RenderExtensions>()
        .and_then(|registry| registry.slots.get(index).copied())
    {
        index += 1;
        if let Some(boxed) = resources.take_boxed(id) {
            taken.push((id, lend, boxed));
        }
    }
}

impl Plugin for RenderPlugin {
    fn name(&self) -> &'static str {
        "RenderPlugin"
    }

    fn build(&self, app: &mut App) {
        let desc = self.desc;
        // Present from the start, so any plugin's start-up system can
        // register its extension whatever order plugins were added in.
        app.resources_mut().init_with(RenderExtensions::default);

        app.add_system_at(Stage::Startup, -100, "render: start", move |ctx| {
            let Some(gpu) = &ctx.gpu else {
                return Ok(());
            };
            let desc = RendererDesc {
                output_format: gpu.surface_format(),
                ..desc
            };
            let renderer = Renderer::new(&gpu.device, &desc)
                .map_err(|error| AppError::game("creating the scene renderer", error))?;
            ctx.resources.insert(renderer);
            ctx.resources.insert(Frame::new());
            Ok(())
        });

        app.add_event_handler("render: target", |ctx, event| {
            if *event != Event::TargetReady {
                return;
            }
            let (Some(gpu), Some(renderer)) = (&ctx.gpu, ctx.resources.get::<Renderer>()) else {
                return;
            };
            let (built, now) = (renderer.desc().output_format, gpu.surface_format());
            if built != now {
                // Everything the game holds is a handle into the
                // renderer; rebuilding it silently would leave every one
                // of them dangling.
                ctx.fail(AppError::Device {
                    context: "restoring the render target",
                    message: format!(
                        "the new surface is {now:?} and the renderer was built for {built:?}"
                    ),
                });
            }
        });

        app.add_system_at(Stage::PreRender, i32::MIN, "render: begin", |ctx| {
            let (time, dt) = (ctx.time.elapsed(), ctx.time.delta());
            if let Some(frame) = ctx.resources.get_mut::<Frame>() {
                frame.clear();
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "shader animation time; an f32 of seconds is what the renderer takes"
                )]
                {
                    frame.time = time as f32;
                }
                frame.dt = dt;
            }
            Ok(())
        });

        // Kept across frames so its capacity is: taking the extensions
        // out and putting them back allocates nothing.
        let mut taken: Vec<Taken> = Vec::new();
        app.add_system(Stage::PostRender, "render: submit", move |ctx| {
            render_frame(ctx, &mut taken)
        });
    }
}

/// The submit: the frame, the renderer and every registered extension
/// leave the map, the frame is rendered, and they all go back.
fn render_frame(ctx: &mut Context, taken: &mut Vec<Taken>) -> Result<(), AppError> {
    let Context { resources, gpu, .. } = ctx;
    let Some(gpu) = gpu.as_mut() else {
        return Ok(());
    };
    if resources
        .get::<Frame>()
        .is_none_or(|frame| frame.views.is_empty())
    {
        return Ok(());
    }
    take_extensions(resources, taken);
    let outcome = match resources.get2_mut::<Renderer, Frame>() {
        Some((renderer, frame)) => {
            let mut lent = taken
                .iter_mut()
                .filter_map(|(_, lend, boxed)| lend(boxed.as_mut()));
            // The renderer takes a slice of extensions. The common
            // counts are built on the stack; only a frame with more
            // than four allocates one.
            match (lent.next(), lent.next(), lent.next(), lent.next()) {
                (None, ..) => submit(gpu, renderer, frame, &mut []),
                (Some(a), None, ..) => submit(gpu, renderer, frame, &mut [a]),
                (Some(a), Some(b), None, _) => submit(gpu, renderer, frame, &mut [a, b]),
                (Some(a), Some(b), Some(c), None) => submit(gpu, renderer, frame, &mut [a, b, c]),
                (Some(a), Some(b), Some(c), Some(d)) => {
                    let mut all = vec![a, b, c, d];
                    all.extend(lent);
                    submit(gpu, renderer, frame, &mut all)
                }
            }
        }
        None => Ok(()),
    };
    for (id, _, boxed) in taken.drain(..) {
        resources.put_boxed(id, boxed);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use renew_math::{Mat4, Vec3};
    use renew_render::View;
    use renew_rhi::{Extent, Format};

    use super::*;
    use crate::RunMode;
    use crate::runner::Runner;

    /// A started run of the scene renderer on a 16x8 offscreen target.
    fn run_with(gpu: Gpu, configure: impl FnOnce(&mut App)) -> Runner<()> {
        let mut app = App::new("render-unit")
            .mode(RunMode::Headless)
            .plugin(RenderPlugin::new());
        configure(&mut app);
        let mut runner = app.into_runner(|_| Ok(())).unwrap();
        runner.ctx.gpu = Some(gpu);
        runner.startup().unwrap();
        runner
    }

    /// Give the frame one view, so it is worth submitting.
    fn look(runner: &mut Runner<()>) {
        let frame = runner.ctx.resources.get_mut::<Frame>().unwrap();
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO, Vec3::Y),
            Mat4::perspective(1.0, 2.0, 0.1, 50.0),
        ));
    }

    fn frames(runner: &Runner<()>) -> u64 {
        runner.ctx.gpu.as_ref().map_or(0, Gpu::frames_rendered)
    }

    /// An offscreen target of `format`, standing in for a new surface.
    fn surface(runner: &Runner<()>, format: Format) -> Target {
        let device = &runner.ctx.gpu.as_ref().unwrap().device;
        let extent = Extent {
            width: 16,
            height: 8,
        };
        Target::Offscreen(device.create_offscreen_target_with(extent, format).unwrap())
    }

    #[test]
    fn a_new_surface_in_another_format_fails_the_run_and_is_never_drawn_into() {
        crate::testing::with_gpu(16, 8, [0.0; 4], |gpu| {
            let mut runner = run_with(gpu, |_| {});
            // The same format again: nothing to object to.
            let same = surface(&runner, Format::Rgba8Srgb);
            runner.ctx.gpu.as_mut().unwrap().target = same;
            runner.dispatch(Event::TargetReady);
            assert!(runner.ctx.failure.is_none());

            let other = surface(&runner, Format::Rgba8Unorm);
            runner.ctx.gpu.as_mut().unwrap().target = other;
            runner.dispatch(Event::TargetReady);
            let failure = runner.ctx.failure.take().map(|error| error.to_string());
            assert!(
                failure
                    .as_deref()
                    .is_some_and(|text| text.contains("restoring the render target")
                        && text.contains("Rgba8Unorm")),
                "{failure:?}"
            );
            // Asked to draw into it anyway, the renderer refuses by name.
            look(&mut runner);
            let mut taken = Vec::new();
            let refused = render_frame(&mut runner.ctx, &mut taken).unwrap_err();
            assert!(
                refused.to_string().contains("rendering the scene"),
                "{refused}"
            );
            assert!(taken.is_empty(), "every extension went back");
        });
    }

    /// An extension that counts the views it was asked to contribute to.
    #[derive(Default)]
    struct Counted(u32);

    impl RenderExtension for Counted {
        fn contribute(
            &mut self,
            phase: renew_render::Phase,
            _: &renew_render::ViewContext,
            _: &mut renew_render::PhaseItems<'_>,
        ) {
            if phase == renew_render::Phase::Opaque {
                self.0 += 1;
            }
        }
    }

    #[test]
    fn a_registered_extension_the_game_removed_is_skipped_and_the_frame_still_drawn() {
        crate::testing::with_gpu(16, 8, [0.0; 4], |gpu| {
            let mut runner = run_with(gpu, |app| {
                app.insert_resource(Counted::default());
                app.add_system_at(Stage::Startup, -50, "register", |ctx| {
                    ctx.resources
                        .require_mut::<RenderExtensions>()?
                        .register::<Counted>();
                    Ok(())
                });
            });
            let mut taken = Vec::new();
            look(&mut runner);
            render_frame(&mut runner.ctx, &mut taken).unwrap();
            let counted = runner.ctx.resources.remove::<Counted>().unwrap();
            assert_eq!(counted.0, 1, "drawn with the extension");
            render_frame(&mut runner.ctx, &mut taken).unwrap();
            assert_eq!(frames(&runner), 2, "and without it");
        });
    }

    #[test]
    fn nothing_is_submitted_without_a_target_a_device_or_a_renderer() {
        crate::testing::with_gpu(16, 8, [0.0; 4], |gpu| {
            let mut runner = run_with(gpu, |_| {});
            let mut taken = Vec::new();
            look(&mut runner);
            // The window's surface is gone.
            runner.ctx.gpu.as_mut().unwrap().target = Target::Lost;
            render_frame(&mut runner.ctx, &mut taken).unwrap();
            assert_eq!(frames(&runner), 0);
            // The game removed the renderer: the frame waits, unsubmitted.
            let renderer = runner.ctx.resources.remove::<Renderer>().unwrap();
            runner.ctx.gpu.as_mut().unwrap().target = surface(&runner, Format::Rgba8Srgb);
            render_frame(&mut runner.ctx, &mut taken).unwrap();
            assert_eq!(frames(&runner), 0);
            // A new surface with no renderer to check it against is fine.
            runner.dispatch(Event::TargetReady);
            assert!(runner.ctx.failure.is_none());
            runner.ctx.resources.insert(renderer);
            // No device at all.
            let gpu = runner.ctx.gpu.take();
            render_frame(&mut runner.ctx, &mut taken).unwrap();
            assert!(
                runner
                    .ctx
                    .resources
                    .get::<Frame>()
                    .is_some_and(|f| !f.views.is_empty())
            );
            runner.ctx.gpu = gpu;
            // The game removed the frame: the next one begins without it.
            runner.ctx.resources.remove::<Frame>();
            let pacing = runner.begin_frame();
            runner.update_phase(pacing).unwrap();
            assert!(
                runner.render_phase().unwrap(),
                "the framework clears instead"
            );
            assert!(!runner.ctx.resources.contains::<Frame>());
        });
    }
}
