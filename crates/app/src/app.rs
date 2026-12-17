//! The builder: configuration, composition, and the three ways to run.

use core::any::TypeId;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

use crate::args::{Args, HELP};
use crate::config::{AppConfig, PresentMode, RunMode};
use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;
use crate::game::Game;
use crate::plugin::{Pending, Plugin, Schedule, Stage, next_buildable};
use crate::report::RunReport;
use crate::resources::Resources;
use crate::runner::{MakeGame, Parts};

/// Where this process's diagnostics go, once a run has asked for a file.
///
/// Process-wide because the diagnostics sink it records is: the sink is
/// installed once and a second installation is a contract violation, so
/// a second run in the same process must not attempt one.
static LOG_FILE: OnceLock<PathBuf> = OnceLock::new();

/// The widest or tallest capture: the largest 2D image a Vulkan device
/// is required to support.
pub const MAX_CAPTURE_SIDE: u32 = 16_384;
/// The most bytes one captured picture may hold (RGBA8): 512 MiB, which
/// the read-back buffer and the encoder each need once.
pub const MAX_CAPTURE_BYTES: u64 = 512 << 20;

/// Send the process's diagnostics to `path`, once; its directory is
/// created as `--record` and `--shot` create theirs.
fn log_to(path: &Path) -> Result<(), AppError> {
    if let Some(current) = LOG_FILE.get() {
        if current == path {
            return Ok(());
        }
        return Err(AppError::Config {
            message: format!(
                "diagnostics already go to {} in this process; one log file per process",
                current.display()
            ),
        });
    }
    if path.as_os_str().is_empty() {
        return Err(AppError::Config {
            message: "--log needs a file to write to".to_string(),
        });
    }
    let io = |error: renew_platform::fs::FsError| AppError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        renew_platform::fs::create_dir_all(parent).map_err(io)?;
    }
    renew_platform::diag::log_to_file(Some(path.to_path_buf()), None).map_err(io)?;
    // A race between two threads starting runs is settled by whichever
    // stored first; the loser's sink installation has already been made
    // or refused by the diagnostics crate itself.
    let _ = LOG_FILE.set(path.to_path_buf());
    Ok(())
}

/// An application being put together: its configuration, its plugins
/// and systems, and finally the game it runs.
///
/// ```no_run
/// use renew_app::{App, AppError, Context, Game};
///
/// struct MyGame;
/// impl Game for MyGame {}
///
/// fn main() -> std::process::ExitCode {
///     App::new("my-game")
///         .title("My Game")
///         .size(1280, 720)
///         .tick_rate(60)
///         .main(|_ctx: &mut Context| Ok::<_, AppError>(MyGame))
/// }
/// ```
pub struct App {
    config: AppConfig,
    schedule: Schedule,
    resources: Resources,
    /// Plugins added and not yet built.
    pending: Vec<Pending>,
    /// Every plugin type added, built or not: a second add is a mistake.
    added: Vec<TypeId>,
    /// Command-line arguments the framework did not consume.
    rest: Vec<String>,
    /// The framework flags, kept so they can be applied again after the
    /// plugins are built: the command line has the last word.
    flags: Option<Args>,
    help: bool,
    /// The first mistake made while building; reported by `run`.
    error: Option<AppError>,
}

impl core::fmt::Debug for App {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("App")
            .field("config", &self.config)
            .field("plugins", &self.added.len())
            .finish_non_exhaustive()
    }
}

impl App {
    /// A new application. `name` is its short name: the device name, the
    /// default window title, the crash-report prefix and the trace
    /// header.
    #[must_use]
    pub fn new(name: &'static str) -> Self {
        Self {
            config: AppConfig::new(name),
            schedule: Schedule::default(),
            resources: Resources::new(),
            pending: Vec::new(),
            added: Vec::new(),
            rest: Vec::new(),
            flags: None,
            help: false,
            error: None,
        }
    }

    /// The window title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.config.title = title.into();
        self
    }

    /// The window's size in logical pixels; the capture size in pixels.
    #[must_use]
    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.config.width = width;
        self.config.height = height;
        self
    }

    /// The smallest the window may be dragged to, in logical pixels.
    #[must_use]
    pub fn min_size(mut self, width: u32, height: u32) -> Self {
        self.config.min_width = width;
        self.config.min_height = height;
        self
    }

    /// Whether the user may resize the window (default yes).
    #[must_use]
    pub fn resizable(mut self, yes: bool) -> Self {
        self.config.resizable = yes;
        self
    }

    /// Start filling the screen, borderless.
    #[must_use]
    pub fn fullscreen(mut self, yes: bool) -> Self {
        self.config.fullscreen = yes;
        self
    }

    /// The window's icon: `width * height * 4` bytes of straight RGBA,
    /// top row first. A picture of the wrong size is ignored.
    #[must_use]
    pub fn icon(mut self, width: u32, height: u32, rgba: Vec<u8>) -> Self {
        self.config.icon = Some((width, height, rgba));
        self
    }

    /// Start with the cursor held and hidden, for mouse look.
    #[must_use]
    pub fn hold_cursor(mut self, yes: bool) -> Self {
        self.config.hold_cursor = yes;
        self
    }

    /// How finished frames reach the screen (default: wait for the
    /// display).
    #[must_use]
    pub fn present_mode(mut self, mode: PresentMode) -> Self {
        self.config.present_mode = mode;
        self
    }

    /// Simulation ticks per second (default 60). The timestep is
    /// `round(1e9 / hz)` nanoseconds.
    #[must_use]
    pub fn tick_rate(mut self, hz: u32) -> Self {
        self.config.tick_rate = hz;
        self
    }

    /// The most wall time, in milliseconds, one frame may feed the
    /// simulation (default 250: 15 ticks at 60 Hz, 30 at 120 Hz). A
    /// longer stall is dropped and counted, never replayed in a burst.
    #[must_use]
    pub fn catch_up_limit_ms(mut self, ms: u32) -> Self {
        self.config.catch_up_limit_ms = ms;
        self
    }

    /// A hard cap on ticks per frame, on top of the time limit.
    #[must_use]
    pub fn max_steps_per_frame(mut self, steps: Option<u32>) -> Self {
        self.config.max_steps_per_frame = steps;
        self
    }

    /// Limit frames per second (default none: the present mode paces).
    #[must_use]
    pub fn frame_limit(mut self, fps: Option<u32>) -> Self {
        self.config.frame_limit = fps;
        self
    }

    /// The limit that applies while the window is not focused (default
    /// 30).
    #[must_use]
    pub fn unfocused_frame_limit(mut self, fps: Option<u32>) -> Self {
        self.config.unfocused_frame_limit = fps;
        self
    }

    /// Stop simulating while the window is not focused (default no).
    #[must_use]
    pub fn pause_when_unfocused(mut self, yes: bool) -> Self {
        self.config.pause_when_unfocused = yes;
        self
    }

    /// Deliver controller buttons and axes while the window is not
    /// focused (default `false`). Off, a controller the player is using
    /// in another application does not reach this one, and focus loss
    /// releases what it held, as it does for keys.
    #[must_use]
    pub fn controllers_when_unfocused(mut self, yes: bool) -> Self {
        self.config.controllers_when_unfocused = yes;
        self
    }

    /// Whether a close request ends the run without asking (default
    /// yes). With `false` the game sees the request as an event and
    /// calls [`Context::quit`] itself.
    #[must_use]
    pub fn quit_on_close(mut self, yes: bool) -> Self {
        self.config.quit_on_close = yes;
        self
    }

    /// The run's seed (default 0; `--seed` overrides).
    #[must_use]
    pub fn seed(mut self, seed: u64) -> Self {
        self.config.seed = seed;
        self
    }

    /// How the run is driven (default windowed; flags override).
    #[must_use]
    pub fn mode(mut self, mode: RunMode) -> Self {
        self.config.mode = mode;
        self
    }

    /// Stop after this many ticks. A headless or capture run always
    /// stops; without a count it runs 600.
    #[must_use]
    pub fn ticks(mut self, ticks: Option<u64>) -> Self {
        self.config.ticks = ticks;
        self
    }

    /// Windowed: stop after this many presented frames.
    #[must_use]
    pub fn frames(mut self, frames: Option<u64>) -> Self {
        self.config.frames = frames;
        self
    }

    /// Capture: where the picture goes. Setting it selects
    /// [`RunMode::Capture`].
    #[must_use]
    pub fn shot(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.shot = Some(path.into());
        self.config.mode = RunMode::Capture;
        self
    }

    /// Linear RGBA that a frame nobody drew is cleared to.
    #[must_use]
    pub fn clear_color(mut self, rgba: [f32; 4]) -> Self {
        self.config.clear_color = rgba;
        self
    }

    /// Ask for the GPU validation layer when it is installed (default:
    /// debug builds).
    #[must_use]
    pub fn validation(mut self, yes: bool) -> Self {
        self.config.validation = yes;
        self
    }

    /// Opt in to crash reports: a panic on the thread running this app,
    /// from device bring-up to the end of shutdown, writes
    /// `<dir>/<name>-crash-<n>.txt` (message, location, backtrace, mode,
    /// tick, frame) before the usual panic output. `dir` is created
    /// when the first report is written. Each run reports its own
    /// crashes: another app running in the same process, on another
    /// thread, neither writes into this one's reports nor is reported
    /// by them.
    #[must_use]
    pub fn crash_reports(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config.crash_dir = Some(dir.into());
        self
    }

    /// Send diagnostics to a file (`--log` overrides).
    #[must_use]
    pub fn log_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.log_file = Some(path.into());
        self
    }

    /// The configuration so far.
    #[must_use]
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// The configuration, for a plugin to adjust.
    pub fn config_mut(&mut self) -> &mut AppConfig {
        &mut self.config
    }

    /// Apply a command line (without the program name): framework flags
    /// override the configuration, everything else is kept for the game
    /// (`ctx.args()`).
    ///
    /// # Errors
    ///
    /// [`AppError::Args`] for a malformed flag.
    pub fn args<I: IntoIterator<Item = String>>(mut self, args: I) -> Result<Self, AppError> {
        let mut parsed = Args::parse(args)?;
        parsed.apply(&mut self.config);
        self.help |= parsed.help;
        self.rest = core::mem::take(&mut parsed.rest);
        self.flags = Some(parsed);
        Ok(self)
    }

    /// Apply the process's own command line.
    ///
    /// # Errors
    ///
    /// [`AppError::Args`] for a malformed flag.
    pub fn args_from_env(self) -> Result<Self, AppError> {
        self.args(std::env::args().skip(1))
    }

    /// Whether `--help` was on the command line.
    #[must_use]
    pub fn help_requested(&self) -> bool {
        self.help
    }

    /// Add a plugin (builder form of [`App::add_plugin`]).
    #[must_use]
    pub fn plugin(mut self, plugin: impl Plugin) -> Self {
        self.add_plugin(plugin);
        self
    }

    /// Add a plugin. It is built when the run starts, after everything
    /// it depends on, so the order plugins are added in does not matter.
    /// Adding the same plugin type twice is reported by [`App::run`].
    pub fn add_plugin<P: Plugin>(&mut self, plugin: P) -> &mut Self {
        let id = TypeId::of::<P>();
        if self.added.contains(&id) {
            self.error.get_or_insert(AppError::Plugin {
                plugin: plugin.name(),
                message: "was added twice".to_string(),
            });
            return self;
        }
        self.added.push(id);
        self.pending.push(Pending {
            id,
            name: plugin.name(),
            dependencies: plugin.dependencies(),
            plugin: Box::new(plugin),
        });
        self
    }

    /// Whether a plugin of type `P` has been added.
    #[must_use]
    pub fn has_plugin<P: Plugin>(&self) -> bool {
        self.added.contains(&TypeId::of::<P>())
    }

    /// Add a system (builder form of [`App::add_system`]).
    #[must_use]
    pub fn system(
        mut self,
        stage: Stage,
        name: &'static str,
        system: impl FnMut(&mut Context) -> Result<(), AppError> + 'static,
    ) -> Self {
        self.add_system(stage, name, system);
        self
    }

    /// Add a system to a stage at order 0: after the game's own hook for
    /// that stage, in the order systems were added.
    pub fn add_system(
        &mut self,
        stage: Stage,
        name: &'static str,
        system: impl FnMut(&mut Context) -> Result<(), AppError> + 'static,
    ) -> &mut Self {
        self.add_system_at(stage, 0, name, system)
    }

    /// Add a system to a stage at an explicit order. A stage runs its
    /// systems in ascending order, ties in the order they were added;
    /// the game's own hook sits between the negative orders and zero.
    pub fn add_system_at(
        &mut self,
        stage: Stage,
        order: i32,
        name: &'static str,
        system: impl FnMut(&mut Context) -> Result<(), AppError> + 'static,
    ) -> &mut Self {
        self.schedule.add(stage, order, name, Box::new(system));
        self
    }

    /// Add an event handler. Handlers hear every [`Event`] before the
    /// game does, in the order they were added.
    pub fn add_event_handler(
        &mut self,
        name: &'static str,
        handler: impl FnMut(&mut Context, &Event) + 'static,
    ) -> &mut Self {
        self.schedule.add_handler(name, Box::new(handler));
        self
    }

    /// Register a source for the run's digest: simulation state that
    /// lives in the resources rather than in the game. The reported
    /// digest folds the game's own with every source, in the order they
    /// were registered.
    pub fn add_digest(
        &mut self,
        name: &'static str,
        source: impl Fn(&Context) -> u64 + 'static,
    ) -> &mut Self {
        self.schedule.add_digest(name, Box::new(source));
        self
    }

    /// The resources inserted so far, for a plugin's `build` to adjust
    /// what an earlier plugin put there.
    pub fn resources_mut(&mut self) -> &mut crate::resources::Resources {
        &mut self.resources
    }

    /// Whether a resource of type `T` has been inserted.
    #[must_use]
    pub fn has_resource<T: 'static>(&self) -> bool {
        self.resources.contains::<T>()
    }

    /// Insert a resource (builder form of [`App::insert_resource`]).
    #[must_use]
    pub fn resource<T: 'static>(mut self, value: T) -> Self {
        self.insert_resource(value);
        self
    }

    /// Insert a resource that exists before the run starts — plain data
    /// a plugin's start-up system or the game will read. Anything that
    /// needs the device is created in a `Startup` system instead.
    pub fn insert_resource<T: 'static>(&mut self, value: T) -> &mut Self {
        self.resources.insert(value);
        self
    }

    /// The names of a stage's systems in the order they will run, with
    /// every plugin built. For tests and for answering "what runs when".
    ///
    /// # Errors
    ///
    /// [`AppError::Plugin`] when the plugins cannot be composed.
    pub fn system_order(&mut self, stage: Stage) -> Result<Vec<&'static str>, AppError> {
        self.build_plugins()?;
        self.schedule.seal();
        Ok(self.schedule.names(stage))
    }

    /// Build every pending plugin, dependencies first. A plugin's
    /// `build` may add further plugins; they join the queue.
    fn build_plugins(&mut self) -> Result<(), AppError> {
        let mut built: Vec<TypeId> = self
            .added
            .iter()
            .copied()
            .filter(|id| !self.pending.iter().any(|pending| pending.id == *id))
            .collect();
        while !self.pending.is_empty() {
            let index = next_buildable(&self.pending, &built)?;
            let next = self.pending.remove(index);
            next.plugin.build(self);
            built.push(next.id);
        }
        Ok(())
    }

    /// Check the configuration can run at all.
    fn validate(&self) -> Result<(), AppError> {
        let refuse = |message: &str| {
            Err(AppError::Config {
                message: message.to_string(),
            })
        };
        let config = &self.config;
        if config.tick_rate == 0 {
            return refuse("the tick rate is zero");
        }
        if config.tick_rate > 10_000 {
            return refuse("the tick rate is above 10 000 Hz");
        }
        if config.width == 0 || config.height == 0 {
            return refuse("the window size has no area");
        }
        if config.mode == RunMode::Capture
            && (config.width > MAX_CAPTURE_SIDE
                || config.height > MAX_CAPTURE_SIDE
                || u64::from(config.width) * u64::from(config.height) * 4 > MAX_CAPTURE_BYTES)
        {
            return Err(AppError::Config {
                message: format!(
                    "a capture of {}x{} is larger than this framework renders offscreen (at most {MAX_CAPTURE_SIDE} pixels a side and {} MiB a picture)",
                    config.width,
                    config.height,
                    MAX_CAPTURE_BYTES >> 20
                ),
            });
        }
        if !config.time_scale.is_finite() || config.time_scale < 0.0 {
            return refuse("the time scale is not a finite number at or above zero");
        }
        // The limit bounds what one frame feeds; the accumulator banks
        // across frames, so a limit shorter than a tick is fine (at 2 Hz
        // a tick comes due every thirty frames). What it must not do is
        // cut every ordinary frame short: a limit below the interval the
        // frame limiter holds frames to would run the game in slow motion.
        if config.catch_up_limit_ms == 0 {
            return refuse(
                "the catch-up limit is zero; a frame must be able to feed the simulation",
            );
        }
        if config.mode == RunMode::Windowed
            && let Some(fps) = config.frame_limit.filter(|fps| *fps > 0)
            && u64::from(config.catch_up_limit_ms).saturating_mul(u64::from(fps)) < 1_000
        {
            return Err(AppError::Config {
                message: format!(
                    "the catch-up limit of {} ms is shorter than a frame at the frame limit of {fps} per second; every frame would lose time",
                    config.catch_up_limit_ms
                ),
            });
        }
        // A replay's input is the trace, and live input is dropped: a
        // recording of it would hold nothing, and with the same path the
        // trace being played would be truncated before it was read again.
        if config.record.is_some() && config.replay.is_some() {
            return refuse(
                "a run cannot record and replay at once; a replay's input is already in its trace",
            );
        }
        if config.mode == RunMode::Capture && config.shot.is_none() {
            return refuse("a capture run needs somewhere to write its picture (`--shot PATH`)");
        }
        if config.shot_every == Some(0) {
            return refuse("a capture sequence needs an interval above zero");
        }
        Ok(())
    }

    /// Run a game that already exists.
    ///
    /// # Errors
    ///
    /// Whatever stopped the run from starting or ended it early.
    pub fn run<G: Game>(self, game: G) -> Result<RunReport, AppError> {
        self.run_with(move |_ctx: &mut Context| Ok(game))
    }

    /// Run a game constructed once the context is complete: `make` is
    /// called after the device and target exist (unless headless) and
    /// after every plugin's start-up system, so the game can hold GPU
    /// objects and read resources from its first line.
    ///
    /// Returns when the run ends: the window closed, the game asked to
    /// quit, or the tick or frame bound was reached.
    ///
    /// # Errors
    ///
    /// [`AppError`] naming what stopped the run from starting or ended
    /// it early; an error from a hook or a system is wrapped in
    /// [`AppError::In`] with the stage it came from.
    pub fn run_with<G: Game>(
        mut self,
        make: impl FnOnce(&mut Context) -> Result<G, AppError> + 'static,
    ) -> Result<RunReport, AppError> {
        // The log first, so that every refusal below — a trace that
        // cannot be read, a plugin that cannot be built, a configuration
        // that cannot run — reaches it.
        if let Some(path) = &self.config.log_file {
            log_to(path)?;
        }
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        // The trace is read before anything is built: its seed is the
        // run's, and a plugin that seeds its state in `build` must see it.
        let replay = match &self.config.replay {
            Some(path) => Some(crate::replay::ReplayFeed::load(path)?),
            None => None,
        };
        self.adopt_replay_seed(replay.as_ref())?;
        self.build_plugins()?;
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        // A plugin's `build` may have adjusted the configuration; the
        // command line overrides it last, and a trace's seed over both.
        if let Some(flags) = &self.flags {
            flags.apply(&mut self.config);
        }
        // A plugin may have named (another) trace in its `build`.
        let replay = match (&self.config.replay, replay) {
            (Some(path), Some(feed)) if feed.path == *path => Some(feed),
            (Some(path), _) => Some(crate::replay::ReplayFeed::load(path)?),
            (None, _) => None,
        };
        // A plugin may have asked for the log in its `build`.
        if let Some(path) = &self.config.log_file {
            log_to(path)?;
        }
        self.adopt_replay_seed(replay.as_ref())?;
        self.validate()?;
        // The run's crash state guards a recording even when no reports
        // are wanted: a panic is exactly when the input that led to it is
        // needed.
        let crash = (self.config.crash_dir.is_some() || self.config.record.is_some()).then(|| {
            crate::crash::CrashState::new(
                self.config
                    .crash_dir
                    .clone()
                    .map(|dir| (dir, self.config.name, self.config.mode)),
            )
        });
        let mode = self.config.mode;
        let parts = Parts {
            config: self.config,
            schedule: self.schedule,
            resources: self.resources,
            args: self.rest,
            crash,
            replay,
        };
        let make: MakeGame<G> = Box::new(make);
        match mode {
            RunMode::Headless => crate::headless::run(parts, make),
            #[cfg(feature = "gpu")]
            RunMode::Capture => crate::capture::run(parts, make),
            #[cfg(not(feature = "gpu"))]
            RunMode::Capture => Err(AppError::Unsupported {
                what: "the capture run mode needs the `gpu` feature",
            }),
            #[cfg(feature = "window")]
            RunMode::Windowed => crate::windowed::run(parts, make),
            #[cfg(not(feature = "window"))]
            RunMode::Windowed => Err(AppError::Unsupported {
                what: "the windowed run mode needs the `window` feature; pass --headless",
            }),
        }
    }

    /// A replay's seed is the run's: adopt the trace's, and refuse a
    /// `--seed` that contradicts it. A seed set in code is overridden —
    /// the trace says what the run was.
    fn adopt_replay_seed(
        &mut self,
        replay: Option<&crate::replay::ReplayFeed>,
    ) -> Result<(), AppError> {
        let Some(recorded) = replay.and_then(|feed| feed.seed) else {
            return Ok(());
        };
        if let Some(asked) = self.flags.as_ref().and_then(|flags| flags.seed)
            && asked != recorded
        {
            return Err(AppError::Replay {
                message: format!(
                    "the trace was recorded with seed {recorded} and --seed asks for {asked}; \
                     a replay runs with the seed it was recorded with"
                ),
            });
        }
        self.config.seed = recorded;
        Ok(())
    }

    /// The whole of a game's `main`: read the process's command line,
    /// run, print the report line (or JSON with `--json`) to standard
    /// output or the error to standard error, and answer with the exit
    /// code — 0 for a run that ended normally, 1 for one that failed (or
    /// that a pause kept short of its ticks), 2 for a command line that
    /// could not be understood.
    ///
    /// A fatal error also goes to the diagnostics sink (the `--log` file)
    /// and, with [`App::crash_reports`], into a report file — a release
    /// build with no console otherwise leaves nothing behind.
    pub fn main<G: Game>(
        self,
        make: impl FnOnce(&mut Context) -> Result<G, AppError> + 'static,
    ) -> ExitCode {
        Self::finish(self.args_from_env(), make)
    }

    /// [`App::main`] from a command line already parsed (or refused).
    #[expect(
        clippy::print_stdout,
        clippy::print_stderr,
        reason = "the terminal half of `main`: the report line, the usage text and the fatal error"
    )]
    fn finish<G: Game>(
        parsed: Result<Self, AppError>,
        make: impl FnOnce(&mut Context) -> Result<G, AppError> + 'static,
    ) -> ExitCode {
        let app = match parsed {
            Ok(app) => app,
            Err(error) => {
                eprintln!("error: {error}\n\n{HELP}");
                return ExitCode::from(error.exit_code());
            }
        };
        if app.help {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        let json = app.config.json;
        let crash_dir = app.config.crash_dir.clone();
        let (name, mode) = (app.config.name, app.config.mode);
        match app.run_with(make) {
            Ok(report) => {
                if json {
                    println!("{}", report.to_json());
                } else {
                    println!("{}", report.line());
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                renew_diag::error!(target: "renew-app", "{name}: the run failed: {error}");
                if let Some(dir) = &crash_dir
                    && let Some(path) =
                        crate::crash::report_error(dir, name, mode, &error.to_string())
                {
                    eprintln!("crash report: {}", path.display());
                }
                eprintln!("error: {error}");
                ExitCode::from(error.exit_code())
            }
        }
    }
}

#[cfg(test)]
impl App {
    /// The run this application would start, assembled with its plugins
    /// built but not started, and with no clock: for the crate's tests
    /// that drive a runner's events and stages by hand.
    pub(crate) fn into_runner<G: Game>(
        mut self,
        make: impl FnOnce(&mut Context) -> Result<G, AppError> + 'static,
    ) -> Result<crate::runner::Runner<G>, AppError> {
        self.build_plugins()?;
        let parts = Parts {
            config: self.config,
            schedule: self.schedule,
            resources: self.resources,
            args: self.rest,
            crash: None,
            replay: None,
        };
        crate::runner::Runner::new(parts, Box::new(make), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(exit: ExitCode) -> String {
        format!("{exit:?}")
    }

    fn line(args: &[&str]) -> Result<App, AppError> {
        App::new("finish").args(args.iter().map(ToString::to_string))
    }

    #[test]
    fn a_run_that_ends_normally_exits_zero() {
        let exit = App::finish(line(&["--headless", "--ticks=3"]), |_: &mut Context| Ok(()));
        assert_eq!(code(exit), code(ExitCode::SUCCESS));
        let exit = App::finish(
            line(&["--headless", "--ticks=3", "--json"]),
            |_: &mut Context| Ok(()),
        );
        assert_eq!(code(exit), code(ExitCode::SUCCESS));
    }

    #[test]
    fn a_help_request_prints_usage_and_runs_nothing() {
        let trace =
            std::env::temp_dir().join(format!("renew-app-help-{}.trace", std::process::id()));
        let record = format!("--record={}", trace.display());
        let app = line(&["--help", "--headless", &record]).unwrap();
        assert!(app.help_requested());
        let exit = App::finish(Ok(app), |_: &mut Context| Ok(()));
        assert!(!trace.exists(), "nothing ran, so nothing was recorded");
        assert_eq!(code(exit), code(ExitCode::SUCCESS));
    }

    #[test]
    fn a_command_line_that_cannot_be_read_exits_two() {
        let exit = App::finish(line(&["--ticks"]), |_: &mut Context| Ok(()));
        assert_eq!(code(exit), code(ExitCode::from(2)));
    }

    #[test]
    fn a_failed_run_exits_one_and_leaves_a_crash_report_when_asked() {
        let dir = std::env::temp_dir().join(format!("renew-app-finish-{}", std::process::id()));
        let app = App::new("finish")
            .crash_reports(&dir)
            .args(["--headless".to_string(), "--ticks=2".to_string()])
            .unwrap();
        let exit = App::finish(Ok(app), |_: &mut Context| -> Result<(), AppError> {
            Err(AppError::msg("the level would not load"))
        });
        assert_eq!(code(exit), code(ExitCode::from(1)));
        let reports: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(reports.len(), 1);
        let text = renew_platform::fs::read_to_string(&reports[0].path()).unwrap();
        assert!(text.contains("the level would not load"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_process_command_line_is_accepted_with_unknown_flags_kept() {
        // The harness's own arguments are not framework flags.
        assert!(App::new("env").args_from_env().is_ok());
    }
}
