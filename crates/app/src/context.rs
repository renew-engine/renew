//! The context: everything the framework hands a game, in one value.

use core::fmt;

use renew_diag::Level;

use crate::audio::Audio;
use crate::config::RunMode;
use crate::error::AppError;
#[cfg(feature = "gpu")]
use crate::gpu::Gpu;
use crate::input::Input;
use crate::resources::Resources;
use crate::time::Time;
use crate::window::Window;

/// What a game is given in every hook.
///
/// The parts are public fields so that disjoint ones can be borrowed at
/// once — a renderer out of [`Context::resources`] drawing into
/// [`Context::gpu`] while reading [`Context::time`].
pub struct Context {
    /// The run's clocks.
    pub time: Time,
    /// Keyboard, pointer and named actions.
    pub input: Input,
    /// The window's facts and requests.
    pub window: Window,
    /// The device and the render target. `None` in a headless run.
    #[cfg(feature = "gpu")]
    pub gpu: Option<Gpu>,
    /// The audio output, or the null device.
    pub audio: Audio,
    /// Services, one per type.
    pub resources: Resources,
    pub(crate) name: &'static str,
    pub(crate) mode: RunMode,
    pub(crate) seed: u64,
    pub(crate) args: Vec<String>,
    pub(crate) quit: bool,
    pub(crate) failure: Option<AppError>,
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("name", &self.name)
            .field("mode", &self.mode)
            .field("time", &self.time)
            .field("window", &self.window)
            .field("resources", &self.resources)
            .finish_non_exhaustive()
    }
}

impl Context {
    /// How this run is driven.
    #[must_use]
    pub fn mode(&self) -> RunMode {
        self.mode
    }

    /// Whether the run has no GPU: skip everything visual.
    #[must_use]
    pub fn is_headless(&self) -> bool {
        self.mode == RunMode::Headless
    }

    /// The run's seed, for the game's own generators.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The application's short name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// End the run: the current frame finishes, then the game shuts down
    /// cleanly.
    pub fn quit(&mut self) {
        self.quit = true;
    }

    /// Whether the run is about to end.
    #[must_use]
    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    /// Take back a quit request made earlier in this frame — for a close
    /// button the game answers with "save first?".
    pub fn cancel_quit(&mut self) {
        self.quit = false;
    }

    /// End the run with an error, from a hook that cannot return one.
    /// The first failure of a frame is the one reported.
    pub fn fail(&mut self, error: AppError) {
        if self.failure.is_none() {
            self.failure = Some(error);
        }
    }

    /// The command-line arguments the framework did not consume, in
    /// order.
    #[must_use]
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The value of an application flag: `--level 3` or `--level=3`
    /// answers `Some("3")` for `"--level"`.
    #[must_use]
    pub fn arg_value(&self, flag: &str) -> Option<&str> {
        let mut args = self.args.iter();
        while let Some(arg) = args.next() {
            if arg == flag {
                return args.next().map(String::as_str);
            }
            if let Some(value) = arg
                .strip_prefix(flag)
                .and_then(|rest| rest.strip_prefix('='))
            {
                return Some(value);
            }
        }
        None
    }

    /// Whether an application flag is present.
    #[must_use]
    pub fn arg_flag(&self, flag: &str) -> bool {
        self.args.iter().any(|arg| arg == flag)
    }

    /// Emit a diagnostic record under the application's name. Goes to
    /// whatever sink the process installed (`--log`, or
    /// [`crate::App::log_file`]); nowhere when there is none.
    pub fn log(&self, level: Level, message: fmt::Arguments<'_>) {
        renew_diag::emit(&renew_diag::Record::new(level, self.name, message));
    }

    /// Log at info level.
    pub fn info(&self, message: &str) {
        self.log(Level::Info, format_args!("{message}"));
    }

    /// Log at warning level.
    pub fn warn(&self, message: &str) {
        self.log(Level::Warn, format_args!("{message}"));
    }

    /// Log at error level.
    pub fn error(&self, message: &str) {
        self.log(Level::Error, format_args!("{message}"));
    }

    /// Use resource `T` together with the rest of the context.
    ///
    /// `T` is taken out of [`Context::resources`], `f` runs with it and
    /// the context, and `T` is put back. Returns `None` — without
    /// calling `f` — when no `T` was inserted. Inside `f`,
    /// `ctx.resources` does not contain `T`.
    ///
    /// This is how a system drives a service that needs the device, the
    /// target or the clock: `ctx.scope(|ctx, renderer: &mut Renderer| …)`.
    pub fn scope<T: 'static, R>(&mut self, f: impl FnOnce(&mut Self, &mut T) -> R) -> Option<R> {
        let id = core::any::TypeId::of::<T>();
        // The box itself is taken and returned, so a scope in a
        // per-frame system allocates nothing.
        let mut boxed = self.resources.take_boxed(id)?;
        let result = boxed.downcast_mut::<T>().map(|value| f(self, value));
        self.resources.put_boxed(id, boxed);
        result
    }
}
