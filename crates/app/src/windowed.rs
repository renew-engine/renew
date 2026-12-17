//! The windowed run mode: the platform's window loop, a swapchain, the
//! real clock.
//!
//! The operating system owns the loop and calls back; this module is the
//! adapter that turns those callbacks into the frame the runner defines.
//! An iteration is: events (input folded, resizes applied, drawing on a
//! redraw request), then `update` — plan the frame from the clock, run
//! its ticks and updates, ask for a redraw.

use renew_event::ExtendedEvent;
use renew_platform::Clock;
use renew_platform::window::{
    LoopControl, NativeWindow, WindowApp, WindowConfig, WindowError, WindowEvent, WindowIcon,
    WindowRef, run_window_app,
};
use renew_rhi::Extent;

use crate::audio::Audio;
use crate::error::AppError;
use crate::event::Event;
use crate::game::Game;
use crate::gpu::{Gpu, Target};
use crate::pacing::{Limiter, frame_interval};
use crate::report::RunReport;
use crate::runner::{MakeGame, Parts, Runner};

/// How often a minimised window's loop turns: there is nothing to draw,
/// and spinning would cost a core to show nobody anything.
const MINIMISED_INTERVAL: u64 = 100_000_000;
/// How often a suspended application's loop turns.
const SUSPENDED_INTERVAL: u64 = 250_000_000;
/// With `--frames`: how long the run may go without presenting a frame
/// before it is called wedged. A bounded run is a scripted one, and a
/// script must end.
#[cfg(not(test))]
const WEDGE_AFTER: u64 = 10_000_000_000;
/// Short in the crate's own tests, which cannot wait ten seconds.
#[cfg(test)]
const WEDGE_AFTER: u64 = 2_000_000;

/// Run in a window and report.
pub(crate) fn run<G: Game>(parts: Parts, make: MakeGame<G>) -> Result<RunReport, AppError> {
    let clock = Clock::start();
    #[cfg_attr(
        not(feature = "gamepad"),
        expect(unused_mut, reason = "set only with controllers")
    )]
    let mut runner = Runner::new(parts, make, Some(clock))?;
    // The controllers take the rumble the game asks for, whenever in the
    // frame it asks — including from `render` and `Last`.
    #[cfg(feature = "gamepad")]
    runner.keep_rumble();
    let config = &runner.config;
    let window = WindowConfig {
        title: config.title.clone(),
        logical_width: f64::from(config.width),
        logical_height: f64::from(config.height),
        resizable: config.resizable,
        min_logical_width: f64::from(config.min_width),
        min_logical_height: f64::from(config.min_height),
    };
    let mut driver = Driver {
        runner,
        native: None,
        limiter: Limiter::default(),
        error: None,
        started: false,
        exiting: false,
        size: Extent {
            width: 0,
            height: 0,
        },
        presented: 0,
        last_progress: 0,
        resized: false,
        #[cfg(feature = "gamepad")]
        pads: renew_platform::gamepad::Gamepads::new(),
        #[cfg(feature = "gamepad")]
        pad_events: Vec::new(),
        #[cfg(feature = "gamepad")]
        rumble: Vec::new(),
    };
    let outcome = run_window_app(&window, &mut driver);
    // The loop normally shuts the run down before it exits; this is the
    // net under a loop that ended some other way.
    let closed = driver.runner.shutdown();
    match outcome {
        Ok(()) => {}
        Err(WindowError::LoopUnavailable { message }) => {
            return Err(AppError::Window {
                message: format!("no window is available here ({message}); pass --headless"),
            });
        }
        Err(error) => {
            return Err(AppError::Window {
                message: error.to_string(),
            });
        }
    }
    if let Some(error) = driver.error {
        return Err(error);
    }
    closed?;
    Ok(driver.runner.report())
}

/// Wait on the calling thread.
///
/// The one place this crate names `std::thread`: the platform crate
/// offers a clock and thread spawning but no sleep, and a frame limiter
/// that spun instead would burn the core it exists to spare.
fn sleep_nanos(nanos: u64) {
    if nanos > 0 {
        std::thread::sleep(core::time::Duration::from_nanos(nanos));
    }
}

struct Driver<G: Game> {
    runner: Runner<G>,
    /// The window, kept for its title bar.
    native: Option<NativeWindow>,
    limiter: Limiter,
    /// The first failure; the loop exits on the next iteration.
    error: Option<AppError>,
    /// The first surface arrived and start-up ran.
    started: bool,
    exiting: bool,
    /// The window's size in physical pixels, as last reported.
    size: Extent,
    presented: u64,
    /// The wall instant a frame was last presented.
    last_progress: u64,
    /// The window changed size since the last frame was drawn.
    resized: bool,
    /// The machine's controllers, polled once a frame.
    #[cfg(feature = "gamepad")]
    pads: renew_platform::gamepad::Gamepads,
    #[cfg(feature = "gamepad")]
    pad_events: Vec<renew_event::GamepadEvent>,
    #[cfg(feature = "gamepad")]
    rumble: Vec<renew_event::RumbleRequest>,
}

impl<G: Game> Driver<G> {
    /// The first surface: device, swapchain, audio, then the run's
    /// start-up.
    fn bring_up(&mut self, native: NativeWindow) -> Result<(), AppError> {
        let config = self.runner.config.clone();
        let device = crate::capture::device(config.name, config.validation)?;
        let target = device
            .create_window_target(native, self.size)
            .map_err(|error| AppError::device("creating the window target", &error))?;
        let ctx = &mut self.runner.ctx;
        let mut gpu = Gpu::new(device, Target::Window(target), config.clear_color);
        let granted = gpu.set_present_mode(config.present_mode)?;
        if granted != config.present_mode {
            renew_diag::info!(
                target: "renew-app",
                "present mode {:?} is not offered here; using {granted:?}",
                config.present_mode
            );
        }
        ctx.gpu = Some(gpu);
        ctx.audio = if config.mute {
            Audio::null("muted")
        } else {
            Audio::open()
        };
        if config.fullscreen {
            ctx.window.set_fullscreen(true);
        }
        if config.hold_cursor {
            ctx.window.hold_cursor(true);
        }
        self.runner.startup()?;
        self.last_progress = self.runner.now();
        Ok(())
    }

    /// A surface after the first: the device survived, the target did
    /// not.
    fn restore_target(&mut self, native: NativeWindow) -> Result<(), AppError> {
        if let Some(gpu) = &mut self.runner.ctx.gpu {
            let target = gpu
                .device
                .create_window_target(native, self.size)
                .map_err(|error| AppError::device("recreating the window target", &error))?;
            let mode = gpu.present_mode();
            gpu.target = Target::Window(target);
            gpu.needs_resize = false;
            gpu.set_present_mode(mode)?;
        }
        self.runner.dispatch(Event::TargetReady);
        self.runner.resync();
        Ok(())
    }

    fn fail(&mut self, error: AppError) {
        self.error.get_or_insert(error);
    }

    /// Rebuild the swapchain for the window's current size.
    fn resize_target(&mut self) {
        let size = self.size;
        if let Some(gpu) = &mut self.runner.ctx.gpu
            && let Err(error) = gpu.resize(size)
        {
            self.fail(error);
        }
    }

    /// Draw the frame the last update prepared, then close it.
    ///
    /// A redraw the operating system asks for on its own (an expose)
    /// between two updates is not a frame: the render stages already ran
    /// for this update, and running them again would draw every layer that
    /// accumulates over a frame twice. The next update asks for the next
    /// redraw. A redraw that follows a resize is different: while the
    /// user drags the window's edge some platforms hold the loop inside
    /// their own and deliver only redraws, so one is answered with a whole
    /// frame — an update, then its drawing — at the new size.
    fn draw(&mut self) {
        let open = self.runner.frame_open() || (self.resized && self.update_half());
        if !open {
            return;
        }
        self.resized = false;
        if self
            .runner
            .ctx
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.needs_resize)
        {
            self.resize_target();
        }
        match self.runner.render_phase() {
            Ok(true) => {
                self.presented = self.presented.saturating_add(1);
                self.last_progress = self.runner.now();
            }
            Ok(false) => {}
            Err(error) => self.fail(error),
        }
        if let Err(error) = self.runner.finish_frame() {
            self.fail(error);
        }
    }

    /// The update half of a frame: the controllers, the plan, the update
    /// stages, and the rumble they asked for. `false` when it failed (the
    /// failure is kept; the loop closes on its next turn).
    fn update_half(&mut self) -> bool {
        if self.error.is_some() || self.exiting || self.runner.ctx.window.suspended {
            return false;
        }
        #[cfg(feature = "gamepad")]
        self.poll_pads();
        let pacing = self.runner.begin_frame();
        if let Err(error) = self.runner.update_phase(pacing) {
            self.fail(error);
            return false;
        }
        #[cfg(feature = "gamepad")]
        self.apply_rumble();
        true
    }

    /// Whether the run has presented the frames it was asked for.
    fn framed_out(&self) -> bool {
        self.runner
            .config
            .frames
            .is_some_and(|bound| self.presented >= bound)
    }

    /// Read the controllers and deliver what changed.
    #[cfg(feature = "gamepad")]
    fn poll_pads(&mut self) {
        self.pads.poll(&mut self.pad_events);
        let mut events = core::mem::take(&mut self.pad_events);
        for event in events.drain(..) {
            self.runner.pad_event(event);
        }
        self.pad_events = events;
    }

    /// Hand this frame's rumble requests to the controllers.
    #[cfg(feature = "gamepad")]
    fn apply_rumble(&mut self) {
        if self.runner.ctx.input.drain_rumble(&mut self.rumble) {
            self.pads.stop_rumble();
        }
        for request in self.rumble.drain(..) {
            // A controller that cannot rumble, or left, is not an error
            // a game can act on.
            let _ = self.pads.rumble(request);
        }
    }

    /// Hand the game's window requests to the loop.
    fn apply_requests(&mut self, control: &mut LoopControl) {
        let window = &mut self.runner.ctx.window;
        if let Some(visible) = window.cursor_visible_request.take() {
            control.set_cursor_visible(visible);
        }
        if let Some(shape) = window.cursor_shape_request.take() {
            control.set_cursor_shape(shape);
        }
        if let Some(filling) = window.fullscreen_request.take() {
            control.set_fullscreen(filling);
        }
        if let Some(held) = window.cursor_request.take() {
            control.hold_cursor(held);
        }
        if let Some(title) = window.title_request.take()
            && let Some(native) = &self.native
        {
            native.set_title(&title);
        }
    }

    /// End the run inside the loop, while the window is still there for
    /// everything drawn on it to be torn down against.
    fn close(&mut self, control: &mut LoopControl) {
        if !self.exiting {
            self.exiting = true;
            #[cfg(feature = "gamepad")]
            self.pads.stop_rumble();
            if let Err(error) = self.runner.shutdown() {
                self.fail(error);
            }
            self.native = None;
        }
        control.exit();
    }

    /// How far apart frames should be right now, if anything limits them.
    fn interval(&self) -> Option<u64> {
        let config = &self.runner.config;
        let window = &self.runner.ctx.window;
        if window.suspended {
            return Some(SUSPENDED_INTERVAL);
        }
        if window.minimised() || window.occluded {
            return Some(MINIMISED_INTERVAL);
        }
        let limit = frame_interval(config.frame_limit);
        if window.focused {
            return limit;
        }
        // Unfocused: the slower of the two limits.
        match (limit, frame_interval(config.unfocused_frame_limit)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

impl<G: Game> WindowApp for Driver<G> {
    fn ready(&mut self, window: &WindowRef<'_>) {
        let (width, height) = window.physical_size();
        self.size = Extent { width, height };
        let native = window.native();
        self.native = Some(native.clone());
        {
            let info = &mut self.runner.ctx.window;
            info.size = [width, height];
            if let Some(scale) = crate::window::sane_scale(window.scale_factor()) {
                info.scale = scale;
            }
            info.exists = true;
            info.suspended = false;
        }
        let outcome = if self.started {
            self.restore_target(native)
        } else {
            self.started = true;
            self.bring_up(native)
        };
        if let Err(error) = outcome {
            self.fail(error);
        }
    }

    fn event(&mut self, event: WindowEvent) {
        if !self.started || self.exiting || self.error.is_some() {
            return;
        }
        match event {
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized { width, height } => {
                self.resized = true;
                self.size = Extent { width, height };
                self.runner.ctx.window.size = [width, height];
                self.resize_target();
                self.runner.os_event(event);
                self.runner.dispatch(Event::TargetResized { width, height });
            }
            WindowEvent::ScaleFactorChanged { scale } => {
                // A scale the platform could not have meant is not passed
                // on: every logical size would divide by it.
                let Some(scale) = crate::window::sane_scale(scale) else {
                    return;
                };
                self.runner.ctx.window.scale = scale;
                self.runner.os_event(event);
            }
            WindowEvent::Focused(focused) => {
                self.runner.ctx.window.focused = focused;
                #[cfg(feature = "gamepad")]
                if !focused {
                    // Nobody is holding a controller that belongs to a
                    // window they have left.
                    self.pads.stop_rumble();
                }
                self.runner.os_event(event);
            }
            WindowEvent::CloseRequested => {
                // Asked first, so the game's handler can take it back.
                if self.runner.config.quit_on_close {
                    self.runner.ctx.quit();
                }
                self.runner.os_event(event);
            }
            other => self.runner.os_event(other),
        }
    }

    fn update(&mut self, control: &mut LoopControl) {
        if self.error.is_some() || self.exiting {
            self.close(control);
            return;
        }
        if !self.started {
            return;
        }
        // A frame drawn from a redraw may have been the last one.
        if self.runner.done() || self.framed_out() {
            self.close(control);
            return;
        }
        // Rumble asked for after the last update (from `render`, `Last`)
        // goes out now rather than being lost.
        #[cfg(feature = "gamepad")]
        self.apply_rumble();
        // The limiter waits at the top of the iteration, before the
        // clock is read: the frame that follows is planned from the
        // freshest time and the freshest input.
        if let Some(interval) = self.interval() {
            let wait = self.limiter.delay(self.runner.now(), interval);
            sleep_nanos(wait);
        }
        if self.runner.ctx.window.suspended {
            return;
        }
        if !self.update_half() {
            self.close(control);
            return;
        }
        self.apply_requests(control);

        let frame_bound = self.runner.config.frames;
        let framed_out = self.framed_out();
        if frame_bound.is_some()
            && self.runner.now().saturating_sub(self.last_progress) > WEDGE_AFTER
        {
            let presented = self.presented;
            self.fail(AppError::Window {
                message: format!(
                    "wedged: {presented} frames presented, none in the last ten seconds"
                ),
            });
        }
        if self.runner.done() || framed_out || self.error.is_some() {
            self.close(control);
            return;
        }

        let drawable = self.runner.ctx.gpu.as_ref().is_some_and(|gpu| {
            // A swapchain waiting to be rebuilt is drawable once it is.
            gpu.drawable() || (gpu.needs_resize && self.size.width > 0 && self.size.height > 0)
        });
        if drawable {
            control.request_redraw();
        } else if let Err(error) = self.runner.finish_frame() {
            // Nothing to draw into: the frame ends here.
            self.fail(error);
        }
    }

    fn extended_event(&mut self, event: ExtendedEvent) {
        if !self.started || self.exiting || self.error.is_some() {
            return;
        }
        match event {
            ExtendedEvent::Occluded(occluded) => self.runner.ctx.window.occluded = occluded,
            ExtendedEvent::CursorLeft => self.runner.cursor_left(),
            _ => {}
        }
        self.runner.dispatch(Event::Extended(event));
    }

    fn surface_lost(&mut self) {
        self.runner.dispatch(Event::SurfaceLost);
        if let Some(gpu) = &mut self.runner.ctx.gpu {
            // Everything built on the window goes before this returns.
            let _ = gpu.device.wait_idle();
            gpu.target = Target::Lost;
        }
        self.native = None;
        self.runner.ctx.window.exists = false;
    }

    fn icon(&self) -> Option<WindowIcon> {
        let (width, height, rgba) = self.runner.config.icon.as_ref()?;
        WindowIcon::from_rgba(*width, *height, rgba.clone()).ok()
    }

    fn suspended(&mut self) {
        self.runner.ctx.window.suspended = true;
        self.runner.dispatch(Event::Suspended);
    }

    fn resumed(&mut self) {
        self.runner.ctx.window.suspended = false;
        // The time spent in the background is not simulated.
        self.runner.resync();
        self.runner.dispatch(Event::Resumed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::context::Context;
    use crate::plugin::Schedule;
    use crate::resources::Resources;
    use renew_event::{CursorShape, KeyCode};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Heard = Rc<RefCell<Vec<String>>>;

    struct Probe {
        heard: Heard,
        fail_in_update: bool,
    }

    impl Game for Probe {
        fn event(&mut self, _: &mut Context, event: &Event) {
            self.heard.borrow_mut().push(format!("{event:?}"));
        }
        fn update(&mut self, _: &mut Context, _: f32) -> Result<(), AppError> {
            if self.fail_in_update {
                return Err(AppError::msg("update failed"));
            }
            Ok(())
        }
    }

    fn driver_with(
        tweak: impl FnOnce(&mut AppConfig),
        fail_in_update: bool,
    ) -> (Driver<Probe>, Heard) {
        let heard: Heard = Rc::default();
        let mut config = AppConfig::new("driver");
        config.frame_limit = None;
        tweak(&mut config);
        let parts = Parts {
            config,
            schedule: Schedule::default(),
            resources: Resources::new(),
            args: Vec::new(),
            crash: None,
            replay: None,
        };
        let game = Probe {
            heard: heard.clone(),
            fail_in_update,
        };
        let make: MakeGame<Probe> = Box::new(move |_| Ok(game));
        let mut runner = Runner::new(parts, make, Some(Clock::start())).unwrap();
        runner.startup().unwrap();
        let driver = Driver {
            runner,
            native: None,
            limiter: Limiter::default(),
            error: None,
            started: true,
            exiting: false,
            size: Extent {
                width: 1280,
                height: 720,
            },
            presented: 0,
            last_progress: 0,
            resized: false,
            #[cfg(feature = "gamepad")]
            pads: renew_platform::gamepad::Gamepads::new(),
            #[cfg(feature = "gamepad")]
            pad_events: Vec::new(),
            #[cfg(feature = "gamepad")]
            rumble: Vec::new(),
        };
        (driver, heard)
    }

    fn driver() -> (Driver<Probe>, Heard) {
        driver_with(|_| {}, false)
    }

    /// Run `body` with an offscreen target standing in for the
    /// swapchain; not at all where there is no Vulkan (an error on a lane
    /// that requires one).
    fn with_target(driver: &mut Driver<Probe>, body: impl FnOnce(&mut Driver<Probe>)) {
        crate::testing::with_gpu(8, 4, [0.0; 4], |gpu| {
            driver.runner.ctx.gpu = Some(gpu);
            body(driver);
        });
    }

    fn key(pressed: bool) -> WindowEvent {
        WindowEvent::Key {
            code: KeyCode::KeyA,
            pressed,
            repeat: false,
        }
    }

    fn count(heard: &Heard, what: &str) -> usize {
        heard
            .borrow()
            .iter()
            .filter(|line| line.contains(what))
            .count()
    }

    #[test]
    fn a_resize_updates_the_window_and_tells_the_game_the_target_changed() {
        let (mut d, heard) = driver();
        d.event(WindowEvent::Resized {
            width: 800,
            height: 600,
        });
        assert_eq!(
            d.size,
            Extent {
                width: 800,
                height: 600
            }
        );
        assert_eq!(d.runner.ctx.window.size(), [800, 600]);
        assert!(d.resized);
        assert_eq!(
            count(&heard, "TargetResized { width: 800, height: 600 }"),
            1
        );
        assert_eq!(count(&heard, "Resized"), 2);
    }

    #[test]
    fn a_scale_that_cannot_be_meant_is_not_passed_on() {
        let (mut d, heard) = driver();
        d.event(WindowEvent::ScaleFactorChanged { scale: 1.5 });
        assert!((d.runner.ctx.window.scale_factor() - 1.5).abs() < f32::EPSILON);
        d.event(WindowEvent::ScaleFactorChanged { scale: 0.0 });
        d.event(WindowEvent::ScaleFactorChanged { scale: f64::NAN });
        assert!((d.runner.ctx.window.scale_factor() - 1.5).abs() < f32::EPSILON);
        assert_eq!(count(&heard, "ScaleFactorChanged"), 1);
    }

    #[test]
    fn focus_and_input_reach_the_run_and_a_close_request_ends_it_unless_the_game_decides() {
        let (mut d, heard) = driver();
        d.event(WindowEvent::Focused(false));
        assert!(!d.runner.ctx.window.focused());
        d.event(WindowEvent::Focused(true));
        d.event(key(true));
        assert!(d.runner.ctx.input.frame_view().key_down(KeyCode::KeyA));
        assert_eq!(count(&heard, "Key"), 1);
        assert!(!d.runner.ctx.quit_requested());
        d.event(WindowEvent::CloseRequested);
        assert!(d.runner.ctx.quit_requested());

        let (mut d, heard) = driver_with(|config| config.quit_on_close = false, false);
        d.event(WindowEvent::CloseRequested);
        assert!(!d.runner.ctx.quit_requested());
        assert_eq!(count(&heard, "CloseRequested"), 1);
    }

    #[test]
    fn nothing_is_heard_before_start_up_during_exit_or_after_a_failure() {
        let (mut d, heard) = driver();
        d.started = false;
        d.event(key(true));
        d.extended_event(ExtendedEvent::Occluded(true));
        d.update(&mut LoopControl::default());
        d.started = true;
        d.exiting = true;
        d.event(key(true));
        d.extended_event(ExtendedEvent::Occluded(true));
        d.exiting = false;
        d.error = Some(AppError::msg("earlier"));
        d.event(key(true));
        d.extended_event(ExtendedEvent::Occluded(true));
        assert_eq!(count(&heard, "Key") + count(&heard, "Occluded"), 0);
        assert!(!d.runner.ctx.window.occluded());
        // The first failure is the one kept.
        d.fail(AppError::msg("second"));
        assert!(d.error.unwrap().to_string().contains("earlier"));
    }

    #[test]
    fn occlusion_and_the_pointer_leaving_are_noted_and_forwarded() {
        let (mut d, heard) = driver();
        d.extended_event(ExtendedEvent::Occluded(true));
        assert!(d.runner.ctx.window.occluded());
        d.event(WindowEvent::PointerMoved { x: 1.0, y: 2.0 });
        d.extended_event(ExtendedEvent::CursorLeft);
        assert_eq!(d.runner.ctx.input.pointer(), None);
        d.extended_event(ExtendedEvent::Scroll(renew_event::ScrollDelta::Lines {
            x: 0.0,
            y: 1.0,
        }));
        assert_eq!(count(&heard, "Extended"), 3);
    }

    #[test]
    fn suspending_and_resuming_tell_the_game_and_a_lost_surface_ends_the_window() {
        let (mut d, heard) = driver();
        d.suspended();
        assert!(d.runner.ctx.window.suspended());
        assert!(!d.update_half(), "a suspended run plans no frame");
        d.resumed();
        assert!(!d.runner.ctx.window.suspended());
        d.runner.ctx.window.exists = true;
        d.surface_lost();
        assert!(!d.runner.ctx.window.exists());
        assert_eq!(count(&heard, "Suspended"), 1);
        assert_eq!(count(&heard, "Resumed"), 1);
        assert_eq!(count(&heard, "SurfaceLost"), 1);
        with_target(&mut d, |d| {
            d.surface_lost();
            assert!(matches!(
                d.runner.ctx.gpu.as_ref().unwrap().target,
                Target::Lost
            ));
        });
    }

    #[test]
    fn the_icon_is_the_configured_picture_when_it_is_the_size_it_says() {
        let (d, _) = driver();
        assert!(d.icon().is_none());
        let (d, _) = driver_with(|c| c.icon = Some((1, 1, vec![9, 8, 7, 6])), false);
        assert!(d.icon().is_some());
        let (d, _) = driver_with(|c| c.icon = Some((2, 2, vec![0; 3])), false);
        assert!(d.icon().is_none());
    }

    #[test]
    fn frames_are_spaced_by_the_slower_of_the_limits_that_apply() {
        let (mut d, _) = driver_with(
            |c| {
                c.frame_limit = Some(100);
                c.unfocused_frame_limit = Some(20);
            },
            false,
        );
        assert_eq!(d.interval(), frame_interval(Some(100)));
        d.runner.ctx.window.focused = false;
        assert_eq!(d.interval(), frame_interval(Some(20)));
        d.runner.config.frame_limit = None;
        assert_eq!(d.interval(), frame_interval(Some(20)));
        d.runner.config.unfocused_frame_limit = None;
        assert_eq!(d.interval(), None);
        d.runner.config.frame_limit = Some(100);
        assert_eq!(d.interval(), frame_interval(Some(100)));
        d.runner.ctx.window.occluded = true;
        assert_eq!(d.interval(), Some(MINIMISED_INTERVAL));
        d.runner.ctx.window.occluded = false;
        d.runner.ctx.window.size = [0, 0];
        assert_eq!(d.interval(), Some(MINIMISED_INTERVAL));
        d.runner.ctx.window.suspended = true;
        assert_eq!(d.interval(), Some(SUSPENDED_INTERVAL));
    }

    #[test]
    fn a_frame_runs_and_the_loop_asks_for_a_redraw_only_with_something_to_draw_into() {
        let (mut d, _) = driver();
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert_eq!(d.runner.ctx.time.frame(), 1);
        assert!(!control.redraw_requested() && !control.exiting());
        with_target(&mut d, |d| {
            let mut control = LoopControl::default();
            d.update(&mut control);
            assert!(control.redraw_requested());
            d.event(WindowEvent::RedrawRequested);
            assert_eq!(d.presented, 1);
            // An expose with no new update is not a frame.
            d.event(WindowEvent::RedrawRequested);
            assert_eq!(d.presented, 1);
        });
    }

    #[test]
    fn a_redraw_after_a_resize_answers_with_a_whole_frame() {
        let (mut d, _) = driver();
        with_target(&mut d, |d| {
            d.event(WindowEvent::Resized {
                width: 8,
                height: 4,
            });
            let frames = d.runner.ctx.time.frame();
            d.event(WindowEvent::RedrawRequested);
            assert_eq!(d.runner.ctx.time.frame(), frames + 1);
            assert_eq!(d.presented, 1);
            assert!(!d.resized);
            // A swapchain waiting to be rebuilt is rebuilt before drawing.
            d.runner.ctx.gpu.as_mut().unwrap().needs_resize = true;
            let mut control = LoopControl::default();
            d.update(&mut control);
            assert!(control.redraw_requested());
            d.event(WindowEvent::RedrawRequested);
            assert!(!d.runner.ctx.gpu.as_ref().unwrap().needs_resize);
            assert_eq!(d.presented, 2);
        });
    }

    #[test]
    fn the_games_window_requests_become_the_loops() {
        let (mut d, _) = driver();
        let window = &mut d.runner.ctx.window;
        window.set_cursor_visible(false);
        window.set_cursor_shape(CursorShape::Text);
        window.set_fullscreen(true);
        window.hold_cursor(true);
        window.set_title("new title");
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert_eq!(control.cursor_visible_request(), Some(false));
        assert_eq!(control.cursor_shape_request(), Some(CursorShape::Text));
        assert_eq!(control.fullscreen_request(), Some(true));
        assert_eq!(control.cursor_request(), Some(true));
        // Taken, not repeated on the next iteration.
        let mut again = LoopControl::default();
        d.update(&mut again);
        assert_eq!(again.cursor_request(), None);
    }

    #[test]
    fn the_run_closes_when_it_is_done_has_framed_out_or_failed() {
        let (mut d, _) = driver();
        d.runner.ctx.quit();
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert!(control.exiting() && d.exiting);
        // Closing twice shuts down once.
        let mut again = LoopControl::default();
        d.update(&mut again);
        assert!(again.exiting());

        let (mut d, _) = driver_with(|c| c.frames = Some(2), false);
        d.presented = 2;
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert!(control.exiting());

        let (mut d, _) = driver_with(|_| {}, true);
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert!(control.exiting());
        assert!(d.error.unwrap().to_string().contains("update failed"));
    }

    #[test]
    fn a_bounded_run_that_presents_nothing_is_called_wedged() {
        let (mut d, _) = driver_with(|c| c.frames = Some(5), false);
        std::thread::sleep(core::time::Duration::from_millis(20));
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert!(control.exiting());
        let text = d.error.unwrap().to_string();
        assert!(text.contains("wedged: 0 frames presented"), "{text}");
    }

    #[test]
    fn a_tick_bound_reached_inside_the_frame_ends_the_loop() {
        let (mut d, _) = driver_with(|c| c.ticks = Some(1), false);
        let mut control = LoopControl::default();
        for _ in 0..500 {
            if control.exiting() {
                break;
            }
            std::thread::sleep(core::time::Duration::from_millis(2));
            d.update(&mut control);
        }
        assert!(control.exiting());
        assert_eq!(d.runner.ctx.time.tick(), 1);
    }

    #[cfg(feature = "gamepad")]
    #[test]
    fn rumble_asked_for_late_in_a_frame_goes_out_and_losing_focus_stops_it() {
        let (mut d, _) = driver();
        d.runner.ctx.input.rumble(renew_event::RumbleRequest {
            pad: renew_event::GamepadId(0),
            low: 1,
            high: 1,
            duration_ms: 10,
        });
        d.update(&mut LoopControl::default());
        d.runner.ctx.input.stop_rumble();
        d.update(&mut LoopControl::default());
        d.event(WindowEvent::Focused(false));
        assert!(!d.runner.ctx.window.focused());
    }

    #[test]
    fn a_frame_limit_makes_the_loop_wait_between_frames() {
        let (mut d, _) = driver_with(|c| c.frame_limit = Some(200), false);
        let clock = Clock::start();
        for _ in 0..4 {
            d.update(&mut LoopControl::default());
        }
        // Four frames at 200 a second leave at least three 5 ms gaps.
        assert!(clock.elapsed_nanos() >= 10_000_000);
        assert_eq!(d.runner.ctx.time.frame(), 4);
    }

    #[test]
    fn a_frame_that_owes_more_ticks_than_the_bound_allows_stops_at_the_bound() {
        let (mut d, _) = driver_with(
            |c| {
                c.tick_rate = 1000;
                c.ticks = Some(2);
            },
            false,
        );
        std::thread::sleep(core::time::Duration::from_millis(30));
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert_eq!(d.runner.ctx.time.tick(), 2, "owed about 30, ran the bound");
        assert!(control.exiting());

        let (mut d, _) = driver_with(|c| c.tick_rate = 1000, false);
        d.runner.ctx.quit();
        std::thread::sleep(core::time::Duration::from_millis(30));
        d.update(&mut LoopControl::default());
        assert_eq!(
            d.runner.ctx.time.tick(),
            0,
            "a quit stops the ticks at once"
        );
    }

    /// A runner (started) whose schedule holds one system.
    fn runner_with(stage: crate::plugin::Stage, run: crate::plugin::SystemFn) -> Runner<Probe> {
        let mut config = AppConfig::new("driver");
        config.frame_limit = None;
        let mut schedule = Schedule::default();
        schedule.add(stage, 0, "test system", run);
        let parts = Parts {
            config,
            schedule,
            resources: Resources::new(),
            args: Vec::new(),
            crash: None,
            replay: None,
        };
        let game = Probe {
            heard: Rc::default(),
            fail_in_update: false,
        };
        let make: MakeGame<Probe> = Box::new(move |_| Ok(game));
        let mut runner = Runner::new(parts, make, Some(Clock::start())).unwrap();
        runner.startup().unwrap();
        runner
    }

    #[test]
    fn a_frame_whose_drawing_never_came_still_ends_and_a_failure_there_is_kept() {
        let (mut d, _) = driver();
        d.runner = runner_with(
            crate::plugin::Stage::Last,
            Box::new(|_| Err(AppError::msg("last failed"))),
        );
        // One update with no redraw, then the loop is asked to end.
        d.update(&mut LoopControl::default());
        d.runner.ctx.quit();
        d.update(&mut LoopControl::default());
        let text = d.error.take().map(|error| error.to_string());
        assert!(
            text.is_some_and(|text| text.contains("last failed")),
            "the Last stage's failure surfaces"
        );
    }

    #[test]
    fn a_shutdown_stage_that_fails_is_reported_by_the_loop() {
        let (mut d, _) = driver();
        d.runner = runner_with(
            crate::plugin::Stage::Shutdown,
            Box::new(|_| Err(AppError::msg("shutdown failed"))),
        );
        d.runner.ctx.quit();
        d.update(&mut LoopControl::default());
        let text = d.error.take().map(|error| error.to_string());
        assert!(text.is_some_and(|text| text.contains("shutdown failed")));
    }

    #[test]
    fn the_render_stages_need_a_drawable_target_and_a_device_that_stays() {
        let (mut d, _) = driver();
        assert!(
            !d.runner.render_phase().unwrap(),
            "no device, nothing drawn"
        );
        // A system that takes the device away mid-frame ends the frame.
        let mut taker = driver();
        taker.0.runner = runner_with(
            crate::plugin::Stage::Render,
            Box::new(|ctx| {
                ctx.gpu = None;
                Ok(())
            }),
        );
        with_target(&mut taker.0, |d| {
            assert!(!d.runner.render_phase().unwrap());
            assert!(d.runner.ctx.gpu.is_none());
        });
    }

    #[test]
    fn a_suspended_run_waits_and_plans_no_frame() {
        let (mut d, _) = driver();
        d.suspended();
        let mut control = LoopControl::default();
        d.update(&mut control);
        assert_eq!(d.runner.ctx.time.frame(), 0);
        assert!(!control.redraw_requested() && !control.exiting());
    }

    #[test]
    fn a_frame_that_is_already_late_is_not_held_back() {
        // Ten frames a second: one every 100 ms.
        let (mut d, _) = driver_with(|c| c.frame_limit = Some(10), false);
        d.update(&mut LoopControl::default());
        std::thread::sleep(core::time::Duration::from_millis(150));
        let clock = Clock::start();
        d.update(&mut LoopControl::default());
        assert!(
            clock.elapsed_nanos() < 100_000_000,
            "a late frame waited {} ns",
            clock.elapsed_nanos()
        );
        assert_eq!(d.runner.ctx.time.frame(), 2);
    }

    #[test]
    fn a_redraw_with_nothing_left_to_draw_into_still_closes_the_frame() {
        let (mut d, _) = driver();
        with_target(&mut d, |d| {
            let mut control = LoopControl::default();
            d.update(&mut control);
            assert!(control.redraw_requested());
            d.runner.ctx.gpu.as_mut().unwrap().target = Target::Lost;
            d.event(WindowEvent::RedrawRequested);
            assert_eq!(d.presented, 0);
            assert!(!d.runner.frame_open());
            assert!(d.error.is_none());
        });
    }

    #[test]
    fn a_failure_while_drawing_or_closing_a_frame_is_kept() {
        for (stage, what) in [
            (crate::plugin::Stage::Render, "render failed"),
            (crate::plugin::Stage::Last, "last failed"),
        ] {
            let (mut d, _) = driver();
            d.runner = runner_with(stage, Box::new(move |_| Err(AppError::msg(what))));
            with_target(&mut d, |d| {
                d.update(&mut LoopControl::default());
                d.event(WindowEvent::RedrawRequested);
                let text = d.error.take().map(|error| error.to_string());
                assert!(
                    text.as_deref().is_some_and(|text| text.contains(what)),
                    "{text:?}"
                );
            });
        }
    }
}
