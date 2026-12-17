//! The extended window vocabulary: what a window reports beyond
//! [`WindowEvent`](crate::WindowEvent).
//!
//! [`WindowEvent`](crate::WindowEvent) is exhaustive on purpose, and the
//! formats that record it match every shape — so it cannot grow without
//! a format revision. Events nothing records yet live here instead and
//! reach an application through a second, defaulted callback.

/// How far a wheel or touchpad scrolled, in the unit the device reported.
///
/// A notched wheel counts lines; a touchpad or a free-spinning wheel
/// counts pixels. They are different quantities — a list scrolls three
/// rows per line and one pixel per pixel — so the unit is kept rather
/// than folded into one number.
///
/// Positive `y` scrolls content down the way a wheel pushed away from the
/// user does; positive `x` scrolls it right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollDelta {
    /// Wheel notches; fractional on high-resolution wheels.
    Lines {
        /// Horizontal lines.
        x: f32,
        /// Vertical lines.
        y: f32,
    },
    /// Physical pixels.
    Pixels {
        /// Horizontal pixels.
        x: f32,
        /// Vertical pixels.
        y: f32,
    },
}

/// What the mouse cursor looks like over the window.
///
/// The shapes every desktop has a system image for. A platform without
/// one of them shows its default arrow instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum CursorShape {
    /// The platform's ordinary arrow.
    #[default]
    Default,
    /// A pointing hand: this is a link or a button.
    Pointer,
    /// An I-beam: text can be selected or typed here.
    Text,
    /// A crosshair, for precise picking.
    Crosshair,
    /// Four arrows: this can be moved.
    Move,
    /// An open hand: this can be grabbed.
    Grab,
    /// A closed hand: this is being dragged.
    Grabbing,
    /// A barred circle: the action is not allowed here.
    NotAllowed,
    /// Busy; input is not being accepted.
    Wait,
    /// Busy in the background; input still works.
    Progress,
    /// A question mark: help is available.
    Help,
    /// A horizontal double arrow, for a left or right edge.
    ResizeHorizontal,
    /// A vertical double arrow, for a top or bottom edge.
    ResizeVertical,
    /// A diagonal double arrow from bottom-left to top-right.
    ResizeNeSw,
    /// A diagonal double arrow from top-left to bottom-right.
    ResizeNwSe,
    /// A column splitter.
    ResizeColumn,
    /// A row splitter.
    ResizeRow,
}

/// A window event outside the recorded vocabulary.
///
/// Non-exhaustive, unlike [`WindowEvent`](crate::WindowEvent): a consumer
/// that ignores what it does not know is correct. The input-trace format
/// records one variant, [`CursorLeft`](Self::CursorLeft), by a word of its
/// own; a new variant records nothing until that format is given a word
/// for it.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ExtendedEvent {
    /// The wheel or touchpad scrolled, in the unit the device reported.
    ///
    /// The same physical scroll also arrives as
    /// [`WindowEvent::Wheel`](crate::WindowEvent::Wheel), where lines have
    /// been scaled to a nominal pixel step. Act on one of the two.
    Scroll(ScrollDelta),
    /// The cursor came inside the window.
    CursorEntered,
    /// The cursor left the window; its last reported position is stale.
    CursorLeft,
    /// The window became fully hidden (`true`) or visible again. A hidden
    /// window has nobody watching and need not be drawn.
    Occluded(bool),
}
