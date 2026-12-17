//! The game UI framework: elements, layout, styling, widgets,
//! interaction and a renderer-agnostic draw list.
//!
//! **Shape.** An [`Interface`] owns a tree of elements addressed by
//! [`ElementId`]. Each element has a [`Layout`] (flex, grid or absolute
//! with anchors), a [`Look`] (plate, border, radius, shadow, text,
//! transform, opacity), classes a [`StyleSheet`] selects on together
//! with interaction [`State`]s, and optionally the behaviour of one of
//! the built-in widgets. The caller feeds [`InputEvent`]s, steps the
//! interface with a time delta and a [`TextMetrics`], drains
//! [`Event`]s, and hands the resulting [`DrawList`] to a renderer.
//!
//! **Determinism.** Every number is [`Fixed`]; no float, clock or hash
//! order is involved. The same events and the same metrics produce the
//! same rectangles, the same events out and the same
//! [`Interface::digest`] on every machine.
//!
//! **Units.** Layout is in logical pixels, origin top-left, y down.
//! [`ScaleMode`] and the DPI scale map logical to physical pixels;
//! input arrives and drawing leaves in physical pixels. Colours are
//! authored sRGB with straight alpha. Time is seconds.

// The framework is wide rather than deep: long builder and solver
// functions, many small numeric conversions that are range-checked
// where they are made, and field names that mirror each other across
// axes. These pedantic lints fight that shape without finding faults.
#![allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::struct_excessive_bools,
    clippy::module_name_repetitions,
    clippy::cognitive_complexity,
    clippy::needless_range_loop,
    clippy::missing_panics_doc
)]

mod bind;
mod draw;
mod fx;
mod input;
mod layout;
mod style;
mod text;
mod tree;
mod types;
mod widgets;

#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "tests/core.rs"]
mod tests_core;
#[cfg(test)]
#[path = "tests/widgets.rs"]
mod tests_widgets;

pub use crate::{Edges, Rect};
pub use bind::{BindTarget, Value};
pub use draw::{DrawCmd, DrawList};
pub use input::{Event, InputDevice, InputEvent, Key, Mods, NavAction, NavDir, PointerButton};
pub use layout::{
    AlignItems, Anchors, Axis, Display, Justify, Layout, MAX_DEPTH, Overflow, Position, Track,
};
pub use renew_fixed::{Angle, Fixed};
pub use style::{
    Animation, AnimationId, Easing, Keyframe, Look, Prop, Rule, Selector, State, StyleSheet, Theme,
    Tokens, Transition, class, ink_on,
};
pub use text::{BAKED_EM, BakedMetrics, FontId, TextAlign, TextMetrics, TextStyle, escape_markup};
pub use tree::{ElementId, HitMode, Interface, ScaleMode, ScreenMatch, WorldAnchor};
pub use types::{
    Border, Color, Corners, Fill, Image, ImageFill, ImageId, ImageMask, Length, Shadow, Transform2,
    pct, px,
};
pub use widgets::{Prompt, ScrollbarStyle, WidgetKind, pulse};
