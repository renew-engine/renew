//! The frame, independent of what drives it.
//!
//! The three run modes differ in where time comes from and where
//! pictures go. What a frame *is* — which stages run, in what order,
//! around which game hooks, with which view of the input — is the same
//! in all of them, and lives here so that it cannot drift between a
//! window and a test.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use renew_event::{ExtendedEvent, GamepadEvent, WindowEvent};
use renew_platform::Clock;

use crate::audio::Audio;
use crate::config::{AppConfig, RunMode};
use crate::context::Context;
use crate::crash::{CrashState, SharedTrace};
use crate::error::AppError;
use crate::event::Event;
use crate::game::Game;
use crate::input::{Input, is_input};
use crate::pacing::{FramePacing, Pacer, StatsTracker};
use crate::plugin::{Schedule, Stage};
use crate::replay::{RecordedWindow, ReplayFeed, TraceFile};
use crate::report::RunReport;
use crate::resources::Resources;
use crate::time::{Time, nanos_to_seconds, nanos_to_seconds_f32};
use crate::window::Window;
use renew_replay::Decoded;

/// The closure that constructs the game once the context is complete.
pub(crate) type MakeGame<G> = Box<dyn FnOnce(&mut Context) -> Result<G, AppError>>;

/// What [`crate::App`] hands a driver: everything it composed.
pub(crate) struct Parts {
    pub(crate) config: AppConfig,
    pub(crate) schedule: Schedule,
    pub(crate) resources: Resources,
    pub(crate) args: Vec<String>,
    pub(crate) crash: Option<Rc<CrashState>>,
    /// The trace to feed, loaded (and its seed adopted) before the
    /// plugins were built.
    pub(crate) replay: Option<ReplayFeed>,
}

/// One run: the context, the schedule, the game, and the frame logic
/// that ties them together.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about where the run is, not states of one machine"
)]
pub(crate) struct Runner<G: Game> {
    pub(crate) ctx: Context,
    pub(crate) config: AppConfig,
    schedule: Schedule,
    game: Option<G>,
    make: Option<MakeGame<G>>,
    pub(crate) pacer: Pacer,
    stats: StatsTracker,
    /// The wall clock. `None` in a synthetic run, so that nothing
    /// measured can reach the game and two runs are the same run.
    clock: Option<Clock>,
    /// The input recording, growing on disk as the run goes; shared
    /// with this run's crash state, which closes it if the game panics.
    recording: Option<SharedTrace>,
    replay: Option<ReplayFeed>,
    /// The tick that returned an error, so a recording of a failed run
    /// reaches the failure when replayed.
    failed_tick: Option<u64>,
    crash: Option<Rc<CrashState>>,
    /// Stop when this many ticks have run.
    pub(crate) tick_limit: Option<u64>,
    started: bool,
    finished: bool,
    /// A frame's update ran and its `Last` stage has not yet.
    last_pending: bool,
    pending_real_dt: u64,
    /// The simulation stood still on the last planned frame, so the
    /// per-tick side of the input is not being fed.
    frozen: bool,
    /// Rumble requests are taken by the driver (controllers exist), so
    /// the end of a frame must not discard them.
    keep_rumble: bool,
    /// An input event that is not a value has been dropped (and said so).
    dropped_malformed: bool,
    /// Scratch for the events that settle up when it moves again.
    resync: Vec<WindowEvent>,
    pad_resync: Vec<GamepadEvent>,
    digest: u64,
    frames_drawn: u64,
    pub(crate) shots: Vec<PathBuf>,
    recorded: Option<PathBuf>,
}

/// Wrap an error with where it surfaced.
fn located(stage: Stage, system: &'static str, error: AppError) -> AppError {
    AppError::In {
        stage,
        system,
        source: Box::new(error),
    }
}

/// Check a trace against the run about to play it, and give a headless
/// run the window the input was recorded against.
fn prepare_replay(
    feed: &ReplayFeed,
    config: &AppConfig,
    dt: u64,
    window: &mut Window,
) -> Result<(), AppError> {
    feed.check_timestep(dt)?;
    if config.ticks.is_none()
        && config.frames.is_none()
        && feed.ticks > ReplayFeed::tick_ceiling(dt)
    {
        return Err(AppError::Replay {
            message: format!(
                "{} says it lasted {} ticks, more than a day of simulation; pass --ticks to say how much of it to play",
                feed.name, feed.ticks
            ),
        });
    }
    if let Some(recorded) = feed.window {
        if config.mode == RunMode::Headless {
            // No window of its own: the run's window is the one the
            // input was recorded against.
            window.size = recorded.size;
            window.scale = recorded.scale;
        } else {
            renew_diag::warn!(
                target: "renew-app",
                "{} was recorded in a {}x{} window at scale {}; this run draws at its own size, and ticks that read the window may differ",
                feed.name,
                recorded.size[0],
                recorded.size[1],
                recorded.scale
            );
        }
    }
    Ok(())
}

impl<G: Game> Runner<G> {
    /// Assemble a run. `clock` is the wall clock of a windowed run and
    /// `None` for a synthetic one.
    pub(crate) fn new(
        parts: Parts,
        make: MakeGame<G>,
        clock: Option<Clock>,
    ) -> Result<Self, AppError> {
        let config = parts.config;
        let dt = config.timestep_nanos();
        let start = clock.map_or(0, |clock| clock.elapsed_nanos());
        let pacer = Pacer::new(
            config.tick_rate,
            config.catch_up_limit_ms,
            config.max_steps_per_frame,
            start,
        );
        let replay = parts.replay;
        let mut window = Window::new(config.width, config.height);
        if let Some(feed) = &replay {
            prepare_replay(feed, &config, dt, &mut window)?;
        }
        let recording = match &config.record {
            Some(path) => Some(Rc::new(RefCell::new(TraceFile::create(
                path,
                config.name,
                dt,
                config.seed,
                RecordedWindow {
                    size: window.size,
                    scale: window.scale,
                },
            )?))),
            None => None,
        };
        let tick_limit = match config.mode {
            // A replay in a window ends with its trace, as a headless
            // one does: past the end there is no input to play.
            RunMode::Windowed => config.ticks.or(replay.as_ref().map(|feed| feed.ticks)),
            // A bounded run replaying a trace lasts as long as the
            // recording did unless told otherwise.
            RunMode::Headless | RunMode::Capture => Some(
                config
                    .ticks
                    .or(config.frames)
                    .or(replay.as_ref().map(|feed| feed.ticks))
                    .unwrap_or_else(|| config.bounded_ticks()),
            ),
        };
        let audio_reason = match config.mode {
            RunMode::Windowed => "the run has not started",
            RunMode::Headless => "a headless run has no audio output",
            RunMode::Capture => "a capture run has no audio output",
        };
        let mut input = Input::new();
        input.set_background_pads(config.controllers_when_unfocused);
        let ctx = Context {
            time: Time::new(config.tick_rate, dt, config.time_scale),
            input,
            window,
            #[cfg(feature = "gpu")]
            gpu: None,
            audio: Audio::null(audio_reason),
            resources: parts.resources,
            name: config.name,
            mode: config.mode,
            seed: config.seed,
            args: parts.args,
            quit: false,
            failure: None,
        };
        let runner = Self {
            ctx,
            config,
            schedule: parts.schedule,
            game: None,
            make: Some(make),
            pacer,
            stats: StatsTracker::new(),
            clock,
            recording,
            replay,
            failed_tick: None,
            crash: parts.crash,
            tick_limit,
            started: false,
            finished: false,
            last_pending: false,
            pending_real_dt: 0,
            frozen: false,
            keep_rumble: false,
            dropped_malformed: false,
            resync: Vec::new(),
            pad_resync: Vec::new(),
            digest: 0,
            frames_drawn: 0,
            shots: Vec::new(),
            recorded: None,
        };
        // From here — device bring-up included — a panic on this thread
        // is this run's crash, until shutdown ends or the run is dropped.
        if let Some(crash) = &runner.crash {
            crash.enter();
        }
        Ok(runner)
    }

    /// Wall nanoseconds, or zero in a synthetic run.
    pub(crate) fn now(&self) -> u64 {
        self.clock.map_or(0, |clock| clock.elapsed_nanos())
    }

    /// Run one stage, with the game's own hook where the stage has one,
    /// then surface anything a hook reported through `Context::fail`.
    fn stage(&mut self, stage: Stage) -> Result<(), AppError> {
        let dt = self.ctx.time.delta;
        let alpha = self.ctx.time.alpha;
        let Self {
            schedule,
            ctx,
            game,
            ..
        } = self;
        match (stage, game.as_mut()) {
            (Stage::FixedUpdate, Some(game)) => schedule.run(
                stage,
                ctx,
                Some(&mut |ctx: &mut Context| game.fixed_update(ctx)),
            ),
            (Stage::Update, Some(game)) => schedule.run(
                stage,
                ctx,
                Some(&mut |ctx: &mut Context| game.update(ctx, dt)),
            ),
            (Stage::Render, Some(game)) => schedule.run(
                stage,
                ctx,
                Some(&mut |ctx: &mut Context| game.render(ctx, alpha)),
            ),
            _ => schedule.run(stage, ctx, None),
        }?;
        match self.ctx.failure.take() {
            Some(error) => Err(located(stage, "reported", error)),
            None => Ok(()),
        }
    }

    /// The start of the run: start-up systems, then the game itself.
    /// The context must be complete — device, target and audio are the
    /// driver's to put in place first.
    pub(crate) fn startup(&mut self) -> Result<(), AppError> {
        self.schedule.seal();
        self.started = true;
        if let Some(recording) = &self.recording {
            // A window run knows its real size and scale only now.
            let window = RecordedWindow {
                size: self.ctx.window.size,
                scale: self.ctx.window.scale,
            };
            if let Ok(mut file) = recording.try_borrow_mut() {
                file.restart(window)?;
            }
            if let Some(crash) = &self.crash {
                crash.guard_recording(recording);
            }
        }
        self.stage(Stage::Startup)?;
        if let Some(make) = self.make.take() {
            let mut game = make(&mut self.ctx)
                .map_err(|error| located(Stage::Startup, "game (construct)", error))?;
            game.init(&mut self.ctx)
                .map_err(|error| located(Stage::Startup, "game (init)", error))?;
            self.game = Some(game);
        }
        if let Some(error) = self.ctx.failure.take() {
            return Err(located(Stage::Startup, "reported", error));
        }
        #[cfg(feature = "gpu")]
        if self.ctx.gpu.is_some() {
            self.dispatch(Event::TargetReady);
        }
        // Anchor after bring-up, so loading is not banked as a burst of
        // catch-up ticks on the first frame.
        let now = self.now();
        self.pacer.resync(now);
        Ok(())
    }

    /// Hand an event to the registered handlers and the game.
    pub(crate) fn dispatch(&mut self, event: Event) {
        let Self {
            schedule,
            ctx,
            game,
            ..
        } = self;
        schedule.dispatch(ctx, &event);
        if let Some(game) = game.as_mut() {
            game.event(ctx, &event);
        }
    }

    /// An event from the operating system.
    ///
    /// Device input and focus changes are what a recording holds, so
    /// while a trace is being replayed the live ones are dropped: the
    /// trace is the run's input.
    pub(crate) fn os_event(&mut self, event: WindowEvent) {
        if is_input(&event) || matches!(event, WindowEvent::Focused(_)) {
            if self.replay.is_some() {
                return;
            }
            // What the simulation hears is exactly what a recording can
            // hold: an event with no trace encoding (a coordinate that is
            // not a number, a character that is not a character) is no
            // input anyone gave, and it is dropped here, recording or not,
            // so a live run and its replay agree.
            if renew_replay::to_trace(event).is_err() {
                if !self.dropped_malformed {
                    self.dropped_malformed = true;
                    renew_diag::warn!(
                        target: "renew-app",
                        "an input event that is not a value was dropped: {event:?}"
                    );
                }
                return;
            }
            if self.frozen_for_events() {
                // The simulation is standing still: this is the pause
                // menu's input. It reaches the per-frame side only and
                // is not part of a recording; `thaw` settles up.
                self.ctx.input.fold_frame(event);
            } else {
                // Delivered before the step numbered "ticks completed".
                self.record(event);
                self.ctx.input.fold(event);
            }
        } else if matches!(
            event,
            WindowEvent::Resized { .. } | WindowEvent::ScaleFactorChanged { .. }
        ) && self.replay.is_none()
        {
            // A scale that is not a positive number is no scale (a window
            // run's driver drops it before it gets here).
            if let WindowEvent::ScaleFactorChanged { scale } = event
                && crate::window::sane_scale(scale).is_none()
            {
                return;
            }
            // The window a tick can read: part of what a replay rebuilds.
            self.record(event);
            // A run with no window of its own applies it here, as its
            // replay will; a window run's driver already has.
            if self.config.mode == RunMode::Headless {
                self.apply_window_event(event);
                return;
            }
        }
        self.dispatch(Event::Window(event));
    }

    /// A resize or a scale change in a run with no window of its own:
    /// the context's window follows it, and handlers hear it. A scale
    /// that is not a positive number is ignored, as a window run's
    /// driver ignores one.
    fn apply_window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized { width, height } => {
                self.ctx.window.size = [width, height];
            }
            WindowEvent::ScaleFactorChanged { scale } => {
                let Some(scale) = crate::window::sane_scale(scale) else {
                    return;
                };
                self.ctx.window.scale = scale;
            }
            _ => {}
        }
        self.dispatch(Event::Window(event));
    }

    /// Whether input arriving now belongs to a simulation that stands
    /// still. Decided from the state the *next* frame will plan with —
    /// pause, time scale, focus — not from the last planned frame, so the
    /// events that arrive just after the game lifts a pause reach the
    /// tick that follows.
    fn frozen_for_events(&self) -> bool {
        if self.replay.is_some() {
            return false;
        }
        let time = &self.ctx.time;
        // A synthetic run has no wall clock for a time scale to act on.
        time.paused
            || (self.clock.is_some() && time.scale <= 0.0)
            || (self.config.pause_when_unfocused && !self.ctx.window.focused)
    }

    /// The pointer left the window. Input like any other: under the
    /// pause rule, recorded (as `leave`), and dropped during a replay,
    /// whose trace says when the pointer left. The driver tells handlers.
    #[cfg(feature = "window")]
    pub(crate) fn cursor_left(&mut self) {
        if self.replay.is_some() {
            return;
        }
        self.ctx.input.pointer_left_frame();
        if !self.frozen_for_events() {
            self.record_left();
            self.ctx.input.pointer_left_tick();
        }
    }

    /// Note in the recording that the pointer left the window.
    fn record_left(&self) {
        if let Some(recording) = &self.recording
            && let Ok(mut file) = recording.try_borrow_mut()
        {
            file.cursor_left(self.ctx.time.tick);
        }
    }

    /// Append one event to the recording, if there is one.
    fn record(&self, event: WindowEvent) {
        if let Some(recording) = &self.recording
            && let Ok(mut file) = recording.try_borrow_mut()
        {
            file.event(self.ctx.time.tick, event);
        }
    }

    /// The simulation is moving again: bring what it reads up to date
    /// with the devices, as events — the same events a recording holds
    /// and a replay feeds, so a session with a pause in it replays to
    /// the state it ended in.
    fn thaw(&mut self) {
        let mut events = core::mem::take(&mut self.resync);
        self.ctx.input.tick_resync(&mut events);
        for event in events.drain(..) {
            self.record(event);
            self.ctx.input.fold_tick(event);
        }
        self.resync = events;
        if self.ctx.input.pointer_left_meanwhile() {
            self.record_left();
            self.ctx.input.pointer_left_tick();
        }
        let mut pads = core::mem::take(&mut self.pad_resync);
        self.ctx.input.tick_resync_pads(&mut pads);
        for event in pads.drain(..) {
            self.ctx.input.fold_pad_tick(event);
        }
        self.pad_resync = pads;
    }

    /// An event from a controller. Controllers are not part of a
    /// recording, and a replay ignores live ones.
    ///
    /// They follow the rules the keyboard follows: while the simulation
    /// stands still they reach the per-frame side only (`thaw` settles
    /// up), and focus loss releases what they held. Unless
    /// [`AppConfig::controllers_when_unfocused`] is set, buttons and axes
    /// are not delivered at all while the window is unfocused — the
    /// player is using that controller somewhere else. Connections are
    /// always delivered.
    pub(crate) fn pad_event(&mut self, event: GamepadEvent) {
        if self.replay.is_some() {
            return;
        }
        let device_input = matches!(
            event,
            GamepadEvent::Button { .. } | GamepadEvent::Axis { .. }
        );
        if device_input && !self.ctx.input.focused() && !self.config.controllers_when_unfocused {
            return;
        }
        // Decided as for keys: from the state the next frame plans with,
        // not the last planned frame — controllers are polled before the
        // frame is planned, right after the game changed the pause.
        if self.frozen_for_events() {
            self.ctx.input.fold_pad_frame(event);
        } else {
            self.ctx.input.fold_pad(event);
        }
        self.dispatch(Event::Gamepad(event));
    }

    /// Deliver the events a script queued through `Input::inject`.
    fn deliver_injected(&mut self) {
        if !self.ctx.input.has_injected() {
            return;
        }
        let mut events = self.ctx.input.take_injected();
        for event in events.drain(..) {
            self.os_event(event);
        }
        self.ctx.input.restore_injected(events);
        for event in self.ctx.input.take_injected_pads() {
            self.pad_event(event);
        }
    }

    /// Deliver every replayed event recorded before the step `tick`.
    fn feed_replay(&mut self, tick: u64) {
        while let Some(decoded) = self.replay.as_mut().and_then(|feed| feed.next_before(tick)) {
            let event = match decoded {
                Decoded::Window(event) => event,
                Decoded::Extended(event) => {
                    if event == ExtendedEvent::CursorLeft {
                        self.ctx.input.pointer_left_frame();
                        self.ctx.input.pointer_left_tick();
                    }
                    self.dispatch(Event::Extended(event));
                    continue;
                }
            };
            match event {
                // The recorded window: rebuilt where the run has none of
                // its own, and left alone where a real one is drawn into.
                WindowEvent::Resized { .. } | WindowEvent::ScaleFactorChanged { .. } => {
                    if self.config.mode == RunMode::Headless {
                        self.apply_window_event(event);
                    }
                }
                _ => {
                    self.ctx.input.fold(event);
                    self.dispatch(Event::Window(event));
                }
            }
        }
    }

    /// Plan the next frame: from the wall clock in a windowed run, one
    /// tick exactly in a synthetic one.
    pub(crate) fn begin_frame(&mut self) -> FramePacing {
        let time = &mut self.ctx.time;
        // A replay plays its ticks back whatever the game makes of the
        // input along the way: the pauses of the recorded session are
        // already in the trace, as the input each one ended with.
        let paused = self.replay.is_none()
            && (time.paused || (self.config.pause_when_unfocused && !self.ctx.window.focused));
        self.pacer.set_scale(time.scale);
        self.pacer.set_paused(paused);
        if core::mem::take(&mut time.step_requested) {
            self.pacer.request_step();
        }
        match self.clock {
            Some(clock) => self.pacer.begin_frame(clock.elapsed_nanos()),
            None => self.pacer.begin_fixed_frame(),
        }
    }

    /// Forget the wall time since the last frame (a suspend, a stall
    /// the driver knows about).
    #[cfg(feature = "window")]
    pub(crate) fn resync(&mut self) {
        let now = self.now();
        self.pacer.resync(now);
    }

    /// The frame's update half: `First`, `PreUpdate`, the planned
    /// ticks, `Update`, `PostUpdate`.
    pub(crate) fn update_phase(&mut self, pacing: FramePacing) -> Result<(), AppError> {
        // A frame whose drawing never came still gets its `Last`.
        self.finish_frame()?;
        if self.frozen && !pacing.frozen {
            self.thaw();
        }
        self.frozen = pacing.frozen;
        let started = self.now();
        {
            let time = &mut self.ctx.time;
            time.frame = time.frame.saturating_add(1);
            time.delta = nanos_to_seconds_f32(pacing.scaled_dt);
            time.real_delta = nanos_to_seconds_f32(pacing.real_dt);
            time.elapsed += nanos_to_seconds(pacing.scaled_dt);
            time.real_elapsed += nanos_to_seconds(pacing.real_dt);
            time.alpha = pacing.alpha;
            time.dropped_ticks = self.pacer.dropped_ticks();
        }
        if let Some(crash) = &self.crash {
            crash.set_frame(self.ctx.time.frame);
        }
        self.deliver_injected();
        self.stage(Stage::First)?;
        self.stage(Stage::PreUpdate)?;

        let ticks_started = self.now();
        let mut executed: u32 = 0;
        for _step in pacing.plan.steps() {
            // The bound is exact, not rounded up to a frame: a windowed
            // run and a headless one given the same `--ticks` stop on
            // the same tick and can be compared.
            if self.ctx.quit || self.reached_tick_limit() {
                break;
            }
            let tick = self.ctx.time.tick;
            self.feed_replay(tick);
            self.deliver_injected();
            if let Some(crash) = &self.crash {
                crash.set_tick(tick);
            }
            self.ctx.time.in_fixed_update = true;
            self.ctx.input.begin_tick();
            let outcome = self
                .stage(Stage::FixedPreUpdate)
                .and_then(|()| self.stage(Stage::FixedUpdate))
                .and_then(|()| self.stage(Stage::FixedPostUpdate));
            self.ctx.input.end_tick();
            self.ctx.time.in_fixed_update = false;
            if outcome.is_err() {
                self.failed_tick = Some(tick);
            }
            outcome?;
            self.ctx.time.tick = tick.saturating_add(1);
            executed = executed.saturating_add(1);
            if let Some(recording) = &self.recording
                && let Ok(mut file) = recording.try_borrow_mut()
            {
                file.ticks_done(self.ctx.time.tick);
            }
        }
        if self.clock.is_some() {
            let cost = self.now().saturating_sub(ticks_started);
            self.pacer.report_step_cost(executed, cost);
        }

        self.stage(Stage::Update)?;
        self.stage(Stage::PostUpdate)?;
        // The frame's edges are spent. Events that arrive from here on
        // belong to the next frame's update, even though this frame's
        // drawing has not happened yet.
        self.ctx.input.end_frame();

        self.stats.frame(pacing.real_dt, executed);
        if self.clock.is_some() {
            self.stats.update_cost(self.now().saturating_sub(started));
        }
        self.ctx.time.stats = self.stats.stats();
        self.last_pending = true;
        self.pending_real_dt = pacing.real_dt;
        Ok(())
    }

    /// The frame's drawing half: `PreRender`, `Render`, `PostRender`,
    /// and a clear if nothing drew. Returns whether a frame reached the
    /// target; `Ok(false)` when there was nothing to draw into.
    #[cfg(feature = "gpu")]
    pub(crate) fn render_phase(&mut self) -> Result<bool, AppError> {
        let before = match &mut self.ctx.gpu {
            Some(gpu) if gpu.drawable() => {
                gpu.drawn = false;
                gpu.frames
            }
            _ => return Ok(false),
        };
        let started = self.now();
        self.stage(Stage::PreRender)?;
        self.stage(Stage::Render)?;
        self.stage(Stage::PostRender)?;
        let Some(gpu) = &mut self.ctx.gpu else {
            return Ok(false);
        };
        if !gpu.drawn {
            gpu.clear_frame()
                .map_err(|error| located(Stage::PostRender, "clear", error))?;
        }
        let presented = gpu.frames > before;
        if self.clock.is_some() {
            self.stats.render_cost(self.now().saturating_sub(started));
            self.ctx.time.stats = self.stats.stats();
        }
        Ok(presented)
    }

    /// Close the frame: the `Last` stage, and the null audio device's
    /// share of the frame's time. Idempotent per frame.
    pub(crate) fn finish_frame(&mut self) -> Result<(), AppError> {
        if !self.last_pending {
            return Ok(());
        }
        self.last_pending = false;
        self.stage(Stage::Last)?;
        self.ctx.audio.pump_null(self.pending_real_dt);
        if !self.keep_rumble {
            self.ctx.input.discard_rumble();
        }
        Ok(())
    }

    /// Whether a frame's update ran and its drawing and `Last` have not:
    /// a redraw now draws that frame.
    #[cfg(feature = "window")]
    pub(crate) fn frame_open(&self) -> bool {
        self.last_pending
    }

    /// The driver hands rumble to controllers itself; keep requests made
    /// late in a frame for it.
    #[cfg(all(feature = "window", feature = "gamepad"))]
    pub(crate) fn keep_rumble(&mut self) {
        self.keep_rumble = true;
    }

    fn reached_tick_limit(&self) -> bool {
        self.tick_limit
            .is_some_and(|limit| self.ctx.time.tick >= limit)
    }

    /// Whether the run should end after this frame.
    pub(crate) fn done(&self) -> bool {
        self.ctx.quit || self.reached_tick_limit()
    }

    /// End the run: the digest, the game's shutdown, the `Shutdown`
    /// stage, the recording — then everything is dropped in the order
    /// that keeps the device alive until last. Runs once; the first
    /// error met is returned after the rest has still been done.
    pub(crate) fn shutdown(&mut self) -> Result<(), AppError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let mut first: Option<AppError> = None;
        if self.started {
            if let Err(error) = self.finish_frame() {
                first.get_or_insert(error);
            }
            let own = self.game.as_ref().map_or(0, |game| game.digest(&self.ctx));
            self.digest = self.schedule.digest(&self.ctx, own);
            self.dispatch(Event::Quit);
            if let Some(game) = self.game.as_mut() {
                game.shutdown(&mut self.ctx);
            }
            if let Err(error) = self.stage(Stage::Shutdown) {
                first.get_or_insert(error);
            }
        }
        if let Some(recording) = self.recording.take() {
            // A run that failed inside a tick is recorded through that
            // tick, so its replay fails the same way.
            let ticks = self.failed_tick.map_or(self.ctx.time.tick, |tick| {
                self.ctx.time.tick.max(tick.saturating_add(1))
            });
            if let Some(crash) = &self.crash {
                crash.forget_recording();
            }
            if let Ok(mut file) = recording.try_borrow_mut() {
                match file.finish(ticks) {
                    Ok(()) => self.recorded = Some(file.path().to_path_buf()),
                    Err(error) => {
                        first.get_or_insert(error);
                    }
                }
            }
        }
        // The game and the services go before the device they drew with.
        self.game = None;
        self.ctx.audio.stop();
        self.ctx.resources.clear();
        // Systems and handlers are closures that may hold what they
        // drew with: they go before the device too.
        self.schedule = Schedule::default();
        #[cfg(feature = "gpu")]
        {
            if let Some(gpu) = &self.ctx.gpu {
                self.frames_drawn = gpu.frames;
                // Nothing may still be executing when targets drop.
                let _ = gpu.device.wait_idle();
            }
            self.ctx.gpu = None;
        }
        // The run is over: a later panic on this thread is not its crash.
        if let Some(crash) = &self.crash {
            crash.leave();
        }
        first.map_or(Ok(()), Err)
    }

    /// The run's summary.
    pub(crate) fn report(&self) -> RunReport {
        RunReport {
            name: self.config.name,
            mode: self.config.mode,
            ticks: self.ctx.time.tick,
            frames: self.ctx.time.frame,
            frames_drawn: self.frames_drawn,
            dropped_ticks: self.pacer.dropped_ticks(),
            digest: self.digest,
            seed: self.config.seed,
            sim_nanos: self.ctx.time.sim_nanos(),
            wall_nanos: self.now(),
            shots: self.shots.clone(),
            recorded: self.recorded.clone(),
            frame_stats: self.stats.stats(),
        }
    }
}

impl<G: Game> Drop for Runner<G> {
    /// A run dropped without its shutdown — unwinding from a panic, or a
    /// driver that returned early — still closes its recording with the
    /// ticks it reached (the crash handling usually has already; closing
    /// is idempotent) and stops answering for this thread's panics.
    fn drop(&mut self) {
        if let Some(recording) = self.recording.take()
            && let Ok(mut file) = recording.try_borrow_mut()
        {
            let ticks = self
                .crash
                .as_ref()
                .map_or(self.ctx.time.tick, |crash| crash.recorded_ticks())
                .max(self.ctx.time.tick);
            let _ = file.finish(ticks);
        }
        if let Some(crash) = &self.crash {
            crash.leave();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use renew_event::KeyCode;

    use super::*;

    /// Writes down whether each tick saw Space go down.
    struct Watch(Rc<RefCell<Vec<bool>>>);

    impl Game for Watch {
        fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
            self.0
                .borrow_mut()
                .push(ctx.input.key_pressed(KeyCode::Space));
            Ok(())
        }
    }

    fn frame<G: Game>(runner: &mut Runner<G>) {
        let pacing = runner.begin_frame();
        runner.update_phase(pacing).unwrap();
        runner.finish_frame().unwrap();
    }

    fn parts(config: AppConfig, replay: Option<ReplayFeed>) -> Parts {
        Parts {
            config,
            schedule: Schedule::default(),
            resources: Resources::new(),
            args: Vec::new(),
            crash: None,
            replay,
        }
    }

    /// Writes down whether each tick saw a pointer in the window.
    #[cfg(feature = "window")]
    struct Pointer(Rc<RefCell<Vec<bool>>>);

    #[cfg(feature = "window")]
    impl Game for Pointer {
        fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
            self.0.borrow_mut().push(ctx.input.pointer().is_some());
            Ok(())
        }
    }

    #[cfg(feature = "window")]
    #[test]
    fn the_pointer_leaving_is_heard_by_ticks_recorded_and_replayed() {
        let dir = std::env::temp_dir()
            .join("renew-app-runner-tests")
            .join(format!("{}-leave", std::process::id()));
        let path = dir.join("leave.trace");
        let mut config = AppConfig::new("leave");
        config.mode = RunMode::Headless;
        config.record = Some(path.clone());
        let live = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&live);
        let mut runner = Runner::new(
            parts(config, None),
            Box::new(move |_| Ok(Pointer(log))),
            None,
        )
        .unwrap();
        runner.startup().unwrap();
        runner.os_event(WindowEvent::PointerMoved { x: 5.0, y: 5.0 });
        frame(&mut runner);
        runner.cursor_left();
        frame(&mut runner);
        // Left during a pause: the tick hears it when the pause ends.
        runner.os_event(WindowEvent::PointerMoved { x: 6.0, y: 6.0 });
        frame(&mut runner);
        runner.ctx.time.set_paused(true);
        frame(&mut runner);
        runner.cursor_left();
        frame(&mut runner);
        runner.ctx.time.set_paused(false);
        frame(&mut runner);
        runner.shutdown().unwrap();
        drop(runner);
        assert_eq!(*live.borrow(), [true, false, true, false]);
        let text = renew_platform::fs::read_to_string(&path).unwrap();
        assert!(text.contains("e 1 leave"), "{text}");

        let mut config = AppConfig::new("leave");
        config.mode = RunMode::Headless;
        let replayed = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&replayed);
        let feed = ReplayFeed::load(&path).unwrap();
        let mut runner = Runner::new(
            parts(config, Some(feed)),
            Box::new(move |_| Ok(Pointer(log))),
            None,
        )
        .unwrap();
        runner.startup().unwrap();
        while !runner.done() {
            frame(&mut runner);
        }
        runner.shutdown().unwrap();
        assert_eq!(*replayed.borrow(), *live.borrow());
        let _ = renew_platform::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_arriving_just_after_a_pause_is_lifted_reaches_the_next_tick() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut config = AppConfig::new("thaw");
        config.mode = RunMode::Headless;
        let log = Rc::clone(&seen);
        let mut runner =
            Runner::new(parts(config, None), Box::new(move |_| Ok(Watch(log))), None).unwrap();
        runner.startup().unwrap();
        frame(&mut runner);
        runner.ctx.time.set_paused(true);
        frame(&mut runner);
        // The game lifts the pause; before the next frame is planned the
        // OS delivers a tap. It belongs to the simulation, not the menu.
        runner.ctx.time.set_paused(false);
        let key = |pressed| WindowEvent::Key {
            code: KeyCode::Space,
            pressed,
            repeat: false,
        };
        runner.os_event(key(true));
        runner.os_event(key(false));
        frame(&mut runner);
        assert_eq!(*seen.borrow(), [false, true]);
    }

    /// Counts how often the game was constructed.
    fn counted(made: &Rc<RefCell<u32>>) -> MakeGame<()> {
        let made = Rc::clone(made);
        Box::new(move |_| {
            *made.borrow_mut() += 1;
            Ok(())
        })
    }

    fn headless(name: &'static str) -> AppConfig {
        let mut config = AppConfig::new(name);
        config.mode = RunMode::Headless;
        config
    }

    /// Parts whose shutdown stage counts its runs.
    fn counting_shutdown(name: &'static str, shut: &Rc<RefCell<u32>>) -> Parts {
        let mut parts = parts(headless(name), None);
        let shut = Rc::clone(shut);
        parts.schedule.add(
            Stage::Shutdown,
            0,
            "count",
            Box::new(move |_| {
                *shut.borrow_mut() += 1;
                Ok(())
            }),
        );
        parts
    }

    #[test]
    fn start_up_builds_the_game_once_and_a_run_never_started_shuts_down_quietly() {
        let (made, shut) = (Rc::new(RefCell::new(0)), Rc::new(RefCell::new(0)));
        let mut runner =
            Runner::new(counting_shutdown("once", &shut), counted(&made), None).unwrap();
        runner.startup().unwrap();
        runner.startup().unwrap();
        runner.shutdown().unwrap();
        assert_eq!((*made.borrow(), *shut.borrow()), (1, 1));

        let mut runner =
            Runner::new(counting_shutdown("never", &shut), counted(&made), None).unwrap();
        runner.shutdown().unwrap();
        assert_eq!(*made.borrow(), 1, "no game was built");
        assert_eq!(*shut.borrow(), 1, "nothing started, nothing shut down");
    }

    #[test]
    fn a_failure_the_game_reported_while_being_built_ends_the_start() {
        let make: MakeGame<()> = Box::new(|ctx| {
            ctx.fail(AppError::msg("half built"));
            Ok(())
        });
        let mut runner = Runner::new(parts(headless("reported"), None), make, None).unwrap();
        let error = runner.startup().unwrap_err();
        assert!(
            matches!(
                &error,
                AppError::In {
                    stage: Stage::Startup,
                    system: "reported",
                    ..
                }
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("half built"), "{error}");
    }

    #[test]
    fn a_frame_still_open_at_shut_down_is_finished_and_its_failure_reported() {
        let mut parts = parts(headless("open"), None);
        parts.schedule.add(
            Stage::Last,
            0,
            "last",
            Box::new(|_| Err(AppError::msg("last failed"))),
        );
        let mut runner = Runner::new(parts, Box::new(|_| Ok(())), None).unwrap();
        runner.startup().unwrap();
        let pacing = runner.begin_frame();
        runner.update_phase(pacing).unwrap();
        let error = runner.shutdown().unwrap_err();
        assert!(error.to_string().contains("last failed"), "{error}");
    }

    #[test]
    fn a_window_event_that_is_not_a_size_or_scale_is_passed_on_untouched() {
        let mut runner =
            Runner::new(parts(headless("apply"), None), Box::new(|_| Ok(())), None).unwrap();
        runner.startup().unwrap();
        let before = runner.ctx.window.size;
        runner.apply_window_event(WindowEvent::Focused(false));
        assert_eq!(runner.ctx.window.size, before);
    }

    #[test]
    fn a_replay_in_a_run_with_its_own_target_keeps_its_size_and_is_never_frozen() {
        let dir = std::env::temp_dir()
            .join("renew-app-runner-tests")
            .join(format!("{}-own-size", std::process::id()));
        let path = dir.join("own.trace");
        let mut config = headless("own-size");
        config.width = 640;
        config.height = 480;
        config.record = Some(path.clone());
        let mut runner = Runner::new(parts(config, None), Box::new(|_| Ok(())), None).unwrap();
        runner.startup().unwrap();
        frame(&mut runner);
        runner.os_event(WindowEvent::Resized {
            width: 320,
            height: 200,
        });
        frame(&mut runner);
        frame(&mut runner);
        runner.shutdown().unwrap();
        drop(runner);

        let mut config = AppConfig::new("own-size");
        config.mode = RunMode::Capture;
        config.width = 300;
        config.height = 100;
        let feed = ReplayFeed::load(&path).unwrap();
        let mut runner =
            Runner::new(parts(config, Some(feed)), Box::new(|_| Ok(())), None).unwrap();
        assert_eq!(
            runner.ctx.window.size,
            [300, 100],
            "not the recorded 640x480"
        );
        runner.startup().unwrap();
        runner.ctx.time.set_paused(true);
        assert!(!runner.frozen_for_events(), "the trace is the input");
        runner.ctx.time.set_paused(false);
        while !runner.done() {
            frame(&mut runner);
        }
        assert_eq!(
            runner.ctx.window.size,
            [300, 100],
            "the recorded resize too"
        );
        runner.shutdown().unwrap();
        let _ = renew_platform::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "window")]
    #[test]
    fn the_live_pointer_leaving_is_not_heard_during_a_replay() {
        let dir = std::env::temp_dir()
            .join("renew-app-runner-tests")
            .join(format!("{}-live-leave", std::process::id()));
        let path = dir.join("live.trace");
        let mut config = headless("live-leave");
        config.record = Some(path.clone());
        let mut runner = Runner::new(parts(config, None), Box::new(|_| Ok(())), None).unwrap();
        runner.startup().unwrap();
        runner.os_event(WindowEvent::PointerMoved { x: 4.0, y: 4.0 });
        frame(&mut runner);
        frame(&mut runner);
        runner.shutdown().unwrap();
        drop(runner);

        let feed = ReplayFeed::load(&path).unwrap();
        let mut runner = Runner::new(
            parts(headless("live-leave"), Some(feed)),
            Box::new(|_| Ok(())),
            None,
        )
        .unwrap();
        runner.startup().unwrap();
        frame(&mut runner);
        let pointer = runner.ctx.input.pointer();
        assert!(pointer.is_some());
        runner.cursor_left();
        assert_eq!(runner.ctx.input.pointer(), pointer);
        let _ = renew_platform::fs::remove_dir_all(&dir);
    }
}
