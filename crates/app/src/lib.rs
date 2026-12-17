//! The application framework: the loop and the plumbing, so that a game
//! is its own code and nothing else.
//!
//! A game implements [`Game`]; [`App`] configures the run, composes
//! [`Plugin`]s and systems into ordered [`Stage`]s, and drives it in one
//! of three [`RunMode`]s — a window on the real clock, headless on a
//! synthetic one, or offscreen capture to PNG. Every hook receives a
//! [`Context`]: time, input, the window, the device and target, audio
//! output, and a typed map of services.
//!
//! ```
//! use renew_app::{App, AppError, Context, Game, RunMode};
//!
//! struct Ball { height: i64, velocity: i64 }
//!
//! impl Game for Ball {
//!     fn fixed_update(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
//!         self.velocity -= 1;
//!         self.height += self.velocity;
//!         if self.height < 0 {
//!             self.height = -self.height;
//!             self.velocity = -self.velocity;
//!         }
//!         Ok(())
//!     }
//!     fn digest(&self, _ctx: &Context) -> u64 {
//!         (self.height as u64) ^ ((self.velocity as u64) << 32)
//!     }
//! }
//!
//! let run = || {
//!     App::new("ball")
//!         .mode(RunMode::Headless)
//!         .tick_rate(120)
//!         .ticks(Some(1000))
//!         .run(Ball { height: 500, velocity: 0 })
//!         .unwrap()
//! };
//! let (first, second) = (run(), run());
//! assert_eq!(first.ticks, 1000);
//! assert_eq!(first.digest, second.digest);
//! ```
//!
//! # Contract
//!
//! - **The simulation tick is fixed and exact.** `fixed_update` runs at
//!   the configured rate with an integer-nanosecond timestep taken from
//!   `renew-frame`; how many ticks a frame runs depends on the wall
//!   clock, what a tick computes never does.
//! - **A headless run reads no clock.** One frame per tick on a
//!   synthetic timeline; nothing measured reaches the game, so the same
//!   build, seed, flags and input trace give the same digest.
//! - **Nothing here panics.** Every failure is an [`AppError`] returned
//!   from [`App::run`], wrapped with the stage it surfaced in.
//! - **No global state.** Everything a run owns travels in its
//!   [`Context`]. The two process-wide hooks — the diagnostics sink and
//!   the crash-report panic hook — are installed only when asked for.
//! - **The operating system is reached through `renew-platform`**, the
//!   GPU through `renew-rhi`; this crate links neither a windowing nor a
//!   graphics library itself, and a build without the `gpu` feature
//!   carries no graphics stack at all.

#![warn(missing_docs)]
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod app;
mod args;
mod audio;
#[cfg(feature = "gpu")]
mod capture;
mod config;
mod context;
mod crash;
mod error;
mod event;
mod game;
#[cfg(feature = "gpu")]
mod gpu;
mod headless;
mod input;
mod pacing;
mod plugin;
pub mod plugins;
mod replay;
mod report;
mod resources;
mod runner;
pub mod screens;
#[cfg(all(test, feature = "gpu"))]
mod testing;
mod time;
mod window;
#[cfg(feature = "window")]
mod windowed;

pub use app::{App, MAX_CAPTURE_BYTES, MAX_CAPTURE_SIDE};
pub use args::{Args, HELP};
pub use audio::Audio;
pub use config::{AppConfig, DEFAULT_BOUNDED_TICKS, PresentMode, RunMode, timestep_nanos};
pub use context::Context;
pub use error::{AppError, ErrorContext};
pub use event::Event;
pub use game::Game;
#[cfg(feature = "gpu")]
pub use gpu::{Gpu, Target};
pub use input::{Input, InputView};
pub use pacing::FrameStats;
pub use plugin::{Plugin, PluginId, Stage};
pub use report::RunReport;
pub use resources::Resources;
pub use time::Time;
pub use window::Window;

/// The diagnostics severity used by [`Context::log`].
pub use renew_diag::Level;
/// The event vocabulary, re-exported so a game names keys, buttons and
/// controllers without a second dependency.
pub use renew_event::{
    CursorShape, ExtendedEvent, GamepadAxis, GamepadButton, GamepadEvent, GamepadId, KeyCode,
    PointerButton, RumbleRequest, ScrollDelta, TouchPhase, WindowEvent,
};
/// The action layer (`renew-input`), re-exported whole: maps, bindings,
/// processors, interactions, players, rebinding. Its `Input` type is the
/// one [`plugins::ActionsPlugin`] drives; it is not [`Input`], which is
/// this crate's view of the raw devices.
pub use renew_input as actions;
/// The simple action-binding vocabulary used by [`Input::bind`].
pub use renew_input::{ActionState, Binding, InputMap};
/// Presentation maths, re-exported so a game needs one dependency to
/// build a camera.
pub use renew_math as math;
/// The rendering interface, re-exported so a game names GPU types
/// without a second dependency.
#[cfg(feature = "gpu")]
pub use renew_rhi as rhi;
