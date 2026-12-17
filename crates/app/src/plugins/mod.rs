//! First-party plugins: engine subsystems composed onto an [`App`] the
//! same way a game's own plugins are.
//!
//! Each one follows the same shape, which is also the shape to copy: a
//! service lives in the context's resources, an event handler feeds it,
//! and systems in the ordered stages drive it. A plugin for a crate that
//! is not a dependency of every build sits behind a cargo feature of its
//! own, so a headless build stays lean.
//!
//! [`App`]: crate::App

mod actions;
#[cfg(feature = "assets")]
mod assets;
#[cfg(feature = "audio-engine")]
mod audio;
#[cfg(feature = "canvas")]
mod canvas;
#[cfg(feature = "render")]
mod render;
#[cfg(feature = "ui")]
mod ui;
#[cfg(feature = "world")]
mod world;

pub use actions::ActionsPlugin;
#[cfg(feature = "assets")]
pub use assets::{AssetsPlugin, Lz4PackCodec};
#[cfg(feature = "audio-engine")]
pub use audio::AudioPlugin;
#[cfg(feature = "canvas")]
pub use canvas::{CanvasLayer, CanvasPlugin};
#[cfg(feature = "render")]
pub use render::{RenderExtensions, RenderPlugin};
#[cfg(feature = "ui")]
pub use ui::{UiLayer, UiPlugin};
#[cfg(feature = "world")]
pub use world::WorldPlugin;
