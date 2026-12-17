//! What the framework tells a game happened.

use renew_event::{ExtendedEvent, GamepadEvent, WindowEvent};

/// One thing that happened, delivered to [`crate::Game::event`] and to
/// every registered event handler as it arrives — before the frame's
/// updates.
///
/// Device input has already been folded into `ctx.input` by the time a
/// handler sees its event, so most games read input from there and use
/// events only for the lifecycle.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A translated operating-system event: keys, pointer, wheel, text,
    /// touch, and the window's own `Resized`, `Focused`,
    /// `ScaleFactorChanged` and `CloseRequested`.
    Window(WindowEvent),
    /// A controller connected, disconnected, or changed a button or an
    /// axis. Windowed runs only; already folded into `ctx.input`.
    Gamepad(GamepadEvent),
    /// What a window reports beyond [`WindowEvent`]: scrolling in the
    /// unit the system gave, the cursor entering or leaving, occlusion.
    Extended(ExtendedEvent),
    /// A render target exists: at start-up, and again after
    /// [`Event::SurfaceLost`]. Anything built against the target's
    /// format or size is (re)created here.
    TargetReady,
    /// The drawable changed size, in physical pixels. `0 × 0` is a
    /// minimised window.
    TargetResized {
        /// New width in physical pixels.
        width: u32,
        /// New height in physical pixels.
        height: u32,
    },
    /// The platform is taking the window's surface away. Everything
    /// built on the target must be dropped before the handler returns.
    SurfaceLost,
    /// The application is no longer in front.
    Suspended,
    /// The application is in front again.
    Resumed,
    /// The run is ending: sent once, before [`crate::Game::shutdown`].
    Quit,
}
