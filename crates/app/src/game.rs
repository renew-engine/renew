//! The trait a game implements.

use crate::context::Context;
use crate::error::AppError;
use crate::event::Event;

/// A game: its own code and nothing else.
///
/// Every method has a default, so a game implements only the hooks it
/// uses. Returning `Err` from a hook ends the run; [`crate::App::run`]
/// returns that error wrapped with the stage it came from.
///
/// ```
/// use renew_app::{App, AppError, Context, Game, RunMode};
///
/// struct Counter { ticks: u64 }
///
/// impl Game for Counter {
///     fn fixed_update(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
///         self.ticks += 1;
///         Ok(())
///     }
///     fn digest(&self, _ctx: &Context) -> u64 { self.ticks }
/// }
///
/// let report = App::new("counter")
///     .mode(RunMode::Headless)
///     .ticks(Some(120))
///     .run(Counter { ticks: 0 })
///     .unwrap();
/// assert_eq!(report.ticks, 120);
/// assert_eq!(report.digest, 120);
/// ```
pub trait Game: 'static {
    /// Once, after the start-up systems (plugins have made their
    /// resources) and before the first tick.
    ///
    /// # Errors
    ///
    /// Whatever stops the game from starting.
    fn init(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let _ = ctx;
        Ok(())
    }

    /// Something happened: an input event, a resize, a lifecycle change.
    /// Called as events arrive, before the frame's updates. Device input
    /// is already folded into `ctx.input`.
    fn event(&mut self, ctx: &mut Context, event: &Event) {
        let _ = (ctx, event);
    }

    /// One deterministic simulation tick. Called zero or more times per
    /// frame; `ctx.time.tick()` is the tick's index and `ctx.input`
    /// answers with per-tick edges. Everything that must replay
    /// identically belongs here and nowhere else.
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let _ = ctx;
        Ok(())
    }

    /// Once per frame, after the frame's ticks. `dt` is the frame's time
    /// step in seconds after time scale and pause: zero while paused,
    /// exactly one tick in headless and capture runs.
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> {
        let _ = (ctx, dt);
        Ok(())
    }

    /// Draw one frame. `alpha` in `[0, 1)` is how far between the last
    /// two ticks the frame stands — blend the two most recent simulation
    /// states by it. Never called in a headless run, while the window is
    /// minimised, or while its surface is gone.
    ///
    /// # Errors
    ///
    /// Whatever makes continuing impossible.
    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let _ = (ctx, alpha);
        Ok(())
    }

    /// Once, when the run ends, while the device and everything in the
    /// context are still alive.
    fn shutdown(&mut self, ctx: &mut Context) {
        let _ = ctx;
    }

    /// A digest of everything that can affect future simulation. Read
    /// once at the end of the run and reported; two runs with the same
    /// seed, flags and input must agree on it. `ctx` is there for state
    /// the game keeps in the resources rather than in itself.
    fn digest(&self, ctx: &Context) -> u64 {
        let _ = ctx;
        0
    }
}

/// An application that is only plugins and systems.
impl Game for () {}
