//! One real windowed session: the window opens, the game's requests
//! reach it, the bounded run ends by itself and reports.
//!
//! Its own harness (`harness = false`): the window loop must own the main
//! thread and starts once per process. Where the machine cannot run it —
//! no display (the loop cannot start), or no Vulkan runtime or no
//! presentation for the window (the device or the window's target cannot
//! be made) — the test prints why and passes, unless `RENEW_FRAME_STRICT`
//! is set. It never waits on a window that shows nothing: a bounded run
//! that presents nothing for ten seconds ends as wedged.

use std::process::ExitCode;

use renew_app::rhi::{ColorTarget, Frame, FramePass};
use renew_app::{
    App, AppError, Context, CursorShape, Game, KeyCode, PresentMode, RunMode, Stage, Target,
};

/// Asks the window for things on the first frames.
struct Session;

impl Game for Session {
    fn init(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        assert!(
            ctx.window.exists(),
            "a window is there before the game starts"
        );
        assert!(
            ctx.window.cursor_held(),
            "the builder asked for a held cursor"
        );
        let Some(gpu) = ctx.gpu.as_ref() else {
            return Err(AppError::msg("a window run started with no device"));
        };
        assert!(matches!(gpu.target, Target::Window(_)));
        // The swapchain's two names for its format agree, and its size
        // is the window's.
        assert_eq!(
            format!("{:?}", gpu.format()),
            format!("{:?}", gpu.surface_format())
        );
        let extent = gpu.extent();
        assert_eq!([extent.width, extent.height], ctx.window.size());
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        match ctx.time.frame() {
            1 => {
                ctx.window.set_title("renew windowed test");
                ctx.window.set_cursor_visible(false);
                ctx.window.set_cursor_shape(CursorShape::Text);
                ctx.window.hold_cursor(false);
            }
            2 => ctx.window.set_cursor_visible(true),
            _ => {}
        }
        if let Some(gpu) = ctx.gpu.as_mut()
            && ctx.time.frame() == 3
        {
            // The present mode may be changed while running; a mode the
            // display does not offer falls back to vsync.
            let granted = gpu.set_present_mode(PresentMode::LowLatency)?;
            assert!(
                matches!(granted, PresentMode::LowLatency | PresentMode::Vsync),
                "{granted:?}"
            );
            assert_eq!(gpu.present_mode(), granted);
            assert_eq!(
                gpu.set_present_mode(PresentMode::Vsync)?,
                PresentMode::Vsync
            );
        }
        // Unmapped by the interface: a key nobody pressed.
        assert!(!ctx.input.key_down(KeyCode::F12));
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        // Every other frame on the general path, cleared to the run's
        // clear colour; the rest are the framework's own clear.
        let Some(gpu) = ctx.gpu.as_mut() else {
            return Ok(());
        };
        if ctx.time.frame().is_multiple_of(2) {
            let before = gpu.frames_rendered();
            let color = [ColorTarget::clear(
                renew_app::rhi::Target::Surface,
                gpu.clear_color(),
            )];
            let passes = [FramePass::new(&color)];
            let presented = gpu.render_frame(&Frame {
                writes: &[],
                passes: &passes,
            })?;
            assert!(gpu.drawn_this_frame());
            assert_eq!(gpu.frames_rendered(), before + u64::from(presented));
        }
        Ok(())
    }
}

/// Why this machine cannot run a window session, when that is what the
/// error says.
fn unavailable(error: &AppError) -> Option<String> {
    match error {
        // The loop could not start (no display), or it started and the
        // platform would not give it a window.
        AppError::Window { message }
            if message.starts_with("no window is available")
                || message.contains("window creation failed") =>
        {
            Some(message.clone())
        }
        // No Vulkan runtime, or none that can present to this window.
        AppError::Device {
            context: "bringing up the GPU device" | "creating the window target",
            message,
        } => Some(message.clone()),
        _ => None,
    }
}

fn main() -> ExitCode {
    let outcome = App::new("windowed-run")
        .title("windowed run")
        .size(160, 90)
        .min_size(80, 45)
        .icon(1, 1, vec![255, 0, 0, 255])
        .hold_cursor(true)
        .present_mode(PresentMode::NoVsync)
        .clear_color([0.1, 0.2, 0.3, 1.0])
        .frames(Some(8))
        .mode(RunMode::Windowed)
        .system(Stage::Last, "noop", |_| Ok(()))
        .run(Session);
    let strict = std::env::var_os("RENEW_FRAME_STRICT").is_some();
    match outcome {
        Ok(report) => {
            assert_eq!(report.mode, RunMode::Windowed);
            assert!(report.frames_drawn >= 8, "{report:?}");
            println!("windowed run: {} frames drawn", report.frames_drawn);
            ExitCode::SUCCESS
        }
        Err(error) => match unavailable(&error) {
            Some(why) if !strict => {
                println!("SKIP windowed run: this machine cannot run one ({why})");
                ExitCode::SUCCESS
            }
            _ => {
                eprintln!("windowed run failed: {error}");
                ExitCode::FAILURE
            }
        },
    }
}
