//! Plain-data configuration: what a run is, before it starts.

use std::path::PathBuf;

/// How a run is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// A window, a device, the real clock.
    Windowed,
    /// No window and no device: a fixed number of ticks on a synthetic
    /// clock, then a state digest.
    Headless,
    /// A device and an offscreen target, no window: ticks on a synthetic
    /// clock, then one frame (or a numbered sequence) written as PNG.
    Capture,
}

impl RunMode {
    /// The mode's name as the report line and the JSON spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windowed => "windowed",
            Self::Headless => "headless",
            Self::Capture => "capture",
        }
    }
}

/// How finished frames reach the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    /// Wait for the display's refresh: no tearing, paced by the monitor.
    #[default]
    Vsync,
    /// Present immediately: lowest latency, may tear, unpaced.
    NoVsync,
    /// Replace the queued frame with the newest one: no tearing, no
    /// queue. Falls back to [`PresentMode::Vsync`] where unsupported.
    LowLatency,
}

/// Everything [`crate::App`]'s builder methods set, as fields.
///
/// A plugin adjusts it through [`crate::App::config_mut`] in its
/// `build`; the command line is applied again after every plugin is
/// built, so a flag that was given has the last word.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "plain settings, each independent of the others"
)]
pub struct AppConfig {
    /// The application's short name: device name, default title, crash
    /// report prefix, trace header. No whitespace.
    pub name: &'static str,
    /// The window title.
    pub title: String,
    /// Window width in logical pixels; capture width in pixels.
    pub width: u32,
    /// Window height in logical pixels; capture height in pixels.
    pub height: u32,
    /// The narrowest the window may be dragged to, logical pixels (0 = no floor).
    pub min_width: u32,
    /// The shortest the window may be dragged to, logical pixels (0 = no floor).
    pub min_height: u32,
    /// Whether the user may resize the window.
    pub resizable: bool,
    /// Start filling the screen (borderless).
    pub fullscreen: bool,
    /// Start with the cursor held and hidden.
    pub hold_cursor: bool,
    /// How frames reach the screen.
    pub present_mode: PresentMode,
    /// Simulation ticks per second.
    pub tick_rate: u32,
    /// The most wall time, in milliseconds, one frame may feed the
    /// simulation; at least one timestep. Time past it is dropped and
    /// counted in whole ticks (`dropped_ticks`), never simulated later.
    pub catch_up_limit_ms: u32,
    /// A hard cap on ticks per frame, applied on top of the time limit.
    pub max_steps_per_frame: Option<u32>,
    /// Frames per second the loop is limited to, if any.
    pub frame_limit: Option<u32>,
    /// The limit that applies while the window is not focused.
    pub unfocused_frame_limit: Option<u32>,
    /// Stop simulating while the window is not focused.
    pub pause_when_unfocused: bool,
    /// Deliver controller buttons and axes while the window is not
    /// focused (default `false`: a controller in use in another
    /// application does not reach this one).
    pub controllers_when_unfocused: bool,
    /// Whether a close request ends the run without asking the game.
    pub quit_on_close: bool,
    /// The run's seed, for the game's own generators.
    pub seed: u64,
    /// How the run is driven.
    pub mode: RunMode,
    /// Stop after this many ticks.
    pub ticks: Option<u64>,
    /// Windowed: stop after this many presented frames.
    pub frames: Option<u64>,
    /// Capture: where the picture goes.
    pub shot: Option<PathBuf>,
    /// Capture: also write a numbered frame every this many ticks.
    pub shot_every: Option<u64>,
    /// Linear RGBA an untouched frame is cleared to.
    pub clear_color: [f32; 4],
    /// Ask for the GPU validation layer when it is installed.
    pub validation: bool,
    /// Use the null audio device whatever the machine has.
    pub mute: bool,
    /// The time scale the run starts with.
    pub time_scale: f32,
    /// Where crash reports go; `None` installs no panic hook.
    pub crash_dir: Option<PathBuf>,
    /// Where diagnostics go; `None` installs no sink.
    pub log_file: Option<PathBuf>,
    /// Write the run's input to this trace file.
    pub record: Option<PathBuf>,
    /// Feed the run's input from this trace file.
    pub replay: Option<PathBuf>,
    /// [`crate::App::main`] prints the report as JSON.
    pub json: bool,
    /// The window's icon: width, height, and `width * height * 4` bytes
    /// of straight RGBA, top row first.
    pub icon: Option<(u32, u32, Vec<u8>)>,
}

/// Ticks a headless or capture run lasts when nothing says otherwise:
/// ten seconds at the default rate.
pub const DEFAULT_BOUNDED_TICKS: u64 = 600;

impl AppConfig {
    /// The defaults for an application called `name`.
    #[must_use]
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            title: name.to_string(),
            width: 1280,
            height: 720,
            min_width: 0,
            min_height: 0,
            resizable: true,
            fullscreen: false,
            hold_cursor: false,
            present_mode: PresentMode::Vsync,
            tick_rate: 60,
            catch_up_limit_ms: 250,
            max_steps_per_frame: None,
            frame_limit: None,
            unfocused_frame_limit: Some(30),
            pause_when_unfocused: false,
            controllers_when_unfocused: false,
            quit_on_close: true,
            seed: 0,
            mode: RunMode::Windowed,
            ticks: None,
            frames: None,
            shot: None,
            shot_every: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            validation: cfg!(debug_assertions),
            mute: false,
            time_scale: 1.0,
            crash_dir: None,
            log_file: None,
            record: None,
            replay: None,
            json: false,
            icon: None,
        }
    }

    /// The fixed timestep in whole nanoseconds: `round(1e9 / tick_rate)`,
    /// never zero. 60 Hz is 16 666 667 ns, 120 Hz is 8 333 333 ns.
    #[must_use]
    pub fn timestep_nanos(&self) -> u64 {
        timestep_nanos(self.tick_rate)
    }

    /// The tick bound a headless or capture run uses: the configured
    /// ticks, else the configured frames, else [`DEFAULT_BOUNDED_TICKS`].
    #[must_use]
    pub fn bounded_ticks(&self) -> u64 {
        self.ticks.or(self.frames).unwrap_or(DEFAULT_BOUNDED_TICKS)
    }
}

/// `round(1e9 / hz)` in integer arithmetic, clamped to at least one
/// nanosecond; a rate of zero is read as one tick per second.
#[must_use]
pub fn timestep_nanos(hz: u32) -> u64 {
    let hz = u64::from(hz.max(1));
    ((1_000_000_000 + hz / 2) / hz).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timestep_matches_the_frame_crates_sixty_hertz() {
        assert_eq!(
            timestep_nanos(60),
            renew_frame::Timestep::HZ_60.nanos().get()
        );
        assert_eq!(timestep_nanos(120), 8_333_333);
        assert_eq!(timestep_nanos(125), 8_000_000);
        assert_eq!(timestep_nanos(0), 1_000_000_000);
        assert_eq!(timestep_nanos(u32::MAX), 1);
    }

    #[test]
    fn a_bounded_run_takes_ticks_then_frames_then_the_default() {
        let mut config = AppConfig::new("t");
        assert_eq!(config.bounded_ticks(), DEFAULT_BOUNDED_TICKS);
        config.frames = Some(30);
        assert_eq!(config.bounded_ticks(), 30);
        config.ticks = Some(7);
        assert_eq!(config.bounded_ticks(), 7);
    }
}
