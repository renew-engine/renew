//! The event vocabulary: what a trace can say happened, spelled in this
//! crate's own words.
//!
//! The vocabulary is owned here rather than borrowed, and one of the two
//! reasons that used to be given for it is no longer true.
//!
//! **The dead half:** naming the engine's event enum once meant pulling
//! in a crate that linked an entire windowing stack, in every build that
//! merely wanted to read a file. That vocabulary now lives in a crate of
//! its own with no dependencies at all, so borrowing it would cost
//! nothing. Recorded rather than quietly dropped, because an argument
//! resting on a premise that has been deleted is the kind of thing a
//! later reader treats as still load-bearing.
//!
//! **The half that survives, and it was always the stronger one:**
//! borrowing would make the meaning of a recorded file hostage to that
//! enum's growth. A variant added upstream would quietly change what an
//! already-written trace means. Owning the words means a new upstream
//! variant changes only what the *conversion* in the application must
//! handle, which is one compile error in one place.
//!
//! Floats are carried as their IEEE-754 bit patterns, never as decimal
//! text. A float value has two zeros and no equality for `NaN`, and
//! decimal text does not survive a round trip through a parser without
//! care; a bit pattern is an integer, compares exactly, and is what a
//! determinism digest absorbs anyway.

use crate::grammar::{OTHER_BUTTON, TOUCH_CANCEL, TOUCH_END, TOUCH_MOVE, TOUCH_START};
use core::fmt;

/// A finite `f64`, carried as its IEEE-754 bit pattern.
///
/// The type exists so that a trace cannot be built which the reader would
/// then refuse: an infinity or a `NaN` is rejected here, at construction,
/// instead of at the moment someone reads the file back. That is what lets
/// the writer be infallible and makes writing and reading exact inverses.
///
/// Equality is on the bit pattern, which is the comparison a byte-exact
/// format needs: positive and negative zero are different traces, because
/// they are different bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiniteF64(u64);

/// A finite `f32`, carried as its IEEE-754 bit pattern. The `f64` type's
/// reasoning applies unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiniteF32(u32);

/// Every bit pattern whose exponent field is all ones is an infinity or a
/// `NaN`; everything else is finite. The test is written on the integer so
/// that no float arithmetic — and so no rounding, no signalling `NaN`, and
/// nothing a compiler flag could relax — takes part in deciding what a
/// file is allowed to contain.
const F64_EXPONENT: u64 = 0x7ff0_0000_0000_0000;
const F32_EXPONENT: u32 = 0x7f80_0000;

impl FiniteF64 {
    /// How many hexadecimal digits the text form carries, after `0x`.
    /// Exactly the width of the type: a shorter or longer field is a
    /// different number silently, so the width is fixed rather than
    /// inferred.
    pub const HEX_DIGITS: usize = 16;

    /// The value's bit pattern, or `None` if it is not finite.
    #[must_use]
    pub const fn new(value: f64) -> Option<Self> {
        Self::from_bits(value.to_bits())
    }

    /// The pattern itself, or `None` if it names an infinity or a `NaN`.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Option<Self> {
        if bits & F64_EXPONENT == F64_EXPONENT {
            None
        } else {
            Some(Self(bits))
        }
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn value(self) -> f64 {
        f64::from_bits(self.0)
    }
}

impl FiniteF32 {
    /// How many hexadecimal digits the text form carries, after `0x`.
    pub const HEX_DIGITS: usize = 8;

    /// The value's bit pattern, or `None` if it is not finite.
    #[must_use]
    pub const fn new(value: f32) -> Option<Self> {
        Self::from_bits(value.to_bits())
    }

    /// The pattern itself, or `None` if it names an infinity or a `NaN`.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        if bits & F32_EXPONENT == F32_EXPONENT {
            None
        } else {
            Some(Self(bits))
        }
    }

    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn value(self) -> f32 {
        f32::from_bits(self.0)
    }
}

/// A physical key, by the name the format writes it under.
///
/// The set is closed on purpose. It is deliberately *not* marked as open
/// to extension: a downstream conversion should stop compiling the day a
/// key is added, which is the only moment anyone can still decide what
/// the new key is called in a file.
///
/// Adding a name here bumps [`FORMAT_VERSION`](crate::FORMAT_VERSION).
/// A name is a word, this format refuses words it does not know rather
/// than skipping them, and so a file using a new one is a file no reader
/// already in the world can read — which is what a version number is
/// for.
///
/// [`TraceKey::Unidentified`] is a first-class name, not a refusal. It is
/// what the windowing seam produces for every physical key outside the
/// mapped set, so treating it as unencodable would abort a recording the
/// first time someone pressed Shift — during exactly the session the
/// recording exists to capture. What is genuinely unrecoverable is *which*
/// physical key it was; the event itself records and replays fine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceKey {
    Escape,
    Space,
    Enter,
    Tab,
    /// Remove the character before the cursor.
    Backspace,
    /// Remove the character at the cursor.
    Delete,
    /// Go to the start of the line.
    Home,
    /// Go to the end of the line.
    End,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    KeyW,
    KeyA,
    KeyS,
    KeyD,
    KeyB,
    KeyC,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyT,
    KeyU,
    KeyV,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    PageUp,
    PageDown,
    Insert,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Backslash,
    Backquote,
    /// The numeric keypad's digits, operators, decimal point, enter and equals.
    ///
    /// Named from version 4; earlier versions could write these only as
    /// [`TraceKey::Unidentified`].
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadSubtract,
    NumpadMultiply,
    NumpadDivide,
    NumpadDecimal,
    NumpadEnter,
    NumpadEqual,
    /// The lock keys, print screen, pause, the platform (Windows / Command)
    /// keys, the context-menu key, F13 to F24 and the international keys.
    /// Named from version 4.
    NumLock,
    CapsLock,
    ScrollLock,
    PrintScreen,
    Pause,
    SuperLeft,
    SuperRight,
    ContextMenu,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    IntlBackslash,
    IntlRo,
    IntlYen,
    /// A physical key outside the mapped set. Encodable, replayable, and
    /// honest about what it does not know.
    Unidentified,
}

impl TraceKey {
    /// Every key, in the order the format documents them.
    ///
    /// The parser reads this table rather than carrying a second one, so
    /// the name a key is written under and the name it is read back from
    /// are the same string in the same place. Adding a variant is a
    /// compile error in [`TraceKey::name`]; adding it here as well is the
    /// author's job, and the count test in this module is what notices.
    pub const ALL: &'static [Self] = &[
        Self::Escape,
        Self::Space,
        Self::Enter,
        Self::Tab,
        Self::Backspace,
        Self::Delete,
        Self::Home,
        Self::End,
        Self::ArrowUp,
        Self::ArrowDown,
        Self::ArrowLeft,
        Self::ArrowRight,
        Self::KeyW,
        Self::KeyA,
        Self::KeyS,
        Self::KeyD,
        Self::KeyB,
        Self::KeyC,
        Self::KeyE,
        Self::KeyF,
        Self::KeyG,
        Self::KeyH,
        Self::KeyI,
        Self::KeyJ,
        Self::KeyK,
        Self::KeyL,
        Self::KeyM,
        Self::KeyN,
        Self::KeyO,
        Self::KeyP,
        Self::KeyQ,
        Self::KeyR,
        Self::KeyT,
        Self::KeyU,
        Self::KeyV,
        Self::KeyX,
        Self::KeyY,
        Self::KeyZ,
        Self::Digit0,
        Self::Digit1,
        Self::Digit2,
        Self::Digit3,
        Self::Digit4,
        Self::Digit5,
        Self::Digit6,
        Self::Digit7,
        Self::Digit8,
        Self::Digit9,
        Self::F1,
        Self::F2,
        Self::F3,
        Self::F4,
        Self::F5,
        Self::F6,
        Self::F7,
        Self::F8,
        Self::F9,
        Self::F10,
        Self::F11,
        Self::F12,
        Self::ShiftLeft,
        Self::ShiftRight,
        Self::ControlLeft,
        Self::ControlRight,
        Self::AltLeft,
        Self::AltRight,
        Self::PageUp,
        Self::PageDown,
        Self::Insert,
        Self::Minus,
        Self::Equal,
        Self::BracketLeft,
        Self::BracketRight,
        Self::Semicolon,
        Self::Quote,
        Self::Comma,
        Self::Period,
        Self::Slash,
        Self::Backslash,
        Self::Backquote,
        Self::Numpad0,
        Self::Numpad1,
        Self::Numpad2,
        Self::Numpad3,
        Self::Numpad4,
        Self::Numpad5,
        Self::Numpad6,
        Self::Numpad7,
        Self::Numpad8,
        Self::Numpad9,
        Self::NumpadAdd,
        Self::NumpadSubtract,
        Self::NumpadMultiply,
        Self::NumpadDivide,
        Self::NumpadDecimal,
        Self::NumpadEnter,
        Self::NumpadEqual,
        Self::NumLock,
        Self::CapsLock,
        Self::ScrollLock,
        Self::PrintScreen,
        Self::Pause,
        Self::SuperLeft,
        Self::SuperRight,
        Self::ContextMenu,
        Self::F13,
        Self::F14,
        Self::F15,
        Self::F16,
        Self::F17,
        Self::F18,
        Self::F19,
        Self::F20,
        Self::F21,
        Self::F22,
        Self::F23,
        Self::F24,
        Self::IntlBackslash,
        Self::IntlRo,
        Self::IntlYen,
        Self::Unidentified,
    ];

    /// The text this key is written as. Lowercase, hyphenated, and never
    /// a bare `up` or `down`, which are the words a key line already uses
    /// for its state.
    #[must_use]
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per key in the vocabulary: an exhaustive table reads best as one match"
    )]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Escape => "escape",
            Self::Space => "space",
            Self::Enter => "enter",
            Self::Tab => "tab",
            Self::Backspace => "backspace",
            Self::Delete => "delete",
            Self::Home => "home",
            Self::End => "end",
            Self::ArrowUp => "arrow-up",
            Self::ArrowDown => "arrow-down",
            Self::ArrowLeft => "arrow-left",
            Self::ArrowRight => "arrow-right",
            Self::KeyW => "key-w",
            Self::KeyA => "key-a",
            Self::KeyS => "key-s",
            Self::KeyD => "key-d",
            Self::KeyB => "key-b",
            Self::KeyC => "key-c",
            Self::KeyE => "key-e",
            Self::KeyF => "key-f",
            Self::KeyG => "key-g",
            Self::KeyH => "key-h",
            Self::KeyI => "key-i",
            Self::KeyJ => "key-j",
            Self::KeyK => "key-k",
            Self::KeyL => "key-l",
            Self::KeyM => "key-m",
            Self::KeyN => "key-n",
            Self::KeyO => "key-o",
            Self::KeyP => "key-p",
            Self::KeyQ => "key-q",
            Self::KeyR => "key-r",
            Self::KeyT => "key-t",
            Self::KeyU => "key-u",
            Self::KeyV => "key-v",
            Self::KeyX => "key-x",
            Self::KeyY => "key-y",
            Self::KeyZ => "key-z",
            Self::Digit0 => "digit-0",
            Self::Digit1 => "digit-1",
            Self::Digit2 => "digit-2",
            Self::Digit3 => "digit-3",
            Self::Digit4 => "digit-4",
            Self::Digit5 => "digit-5",
            Self::Digit6 => "digit-6",
            Self::Digit7 => "digit-7",
            Self::Digit8 => "digit-8",
            Self::Digit9 => "digit-9",
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::F3 => "f3",
            Self::F4 => "f4",
            Self::F5 => "f5",
            Self::F6 => "f6",
            Self::F7 => "f7",
            Self::F8 => "f8",
            Self::F9 => "f9",
            Self::F10 => "f10",
            Self::F11 => "f11",
            Self::F12 => "f12",
            Self::ShiftLeft => "shift-left",
            Self::ShiftRight => "shift-right",
            Self::ControlLeft => "control-left",
            Self::ControlRight => "control-right",
            Self::AltLeft => "alt-left",
            Self::AltRight => "alt-right",
            Self::PageUp => "page-up",
            Self::PageDown => "page-down",
            Self::Insert => "insert",
            Self::Minus => "minus",
            Self::Equal => "equal",
            Self::BracketLeft => "bracket-left",
            Self::BracketRight => "bracket-right",
            Self::Semicolon => "semicolon",
            Self::Quote => "quote",
            Self::Comma => "comma",
            Self::Period => "period",
            Self::Slash => "slash",
            Self::Backslash => "backslash",
            Self::Backquote => "backquote",
            Self::Numpad0 => "numpad-0",
            Self::Numpad1 => "numpad-1",
            Self::Numpad2 => "numpad-2",
            Self::Numpad3 => "numpad-3",
            Self::Numpad4 => "numpad-4",
            Self::Numpad5 => "numpad-5",
            Self::Numpad6 => "numpad-6",
            Self::Numpad7 => "numpad-7",
            Self::Numpad8 => "numpad-8",
            Self::Numpad9 => "numpad-9",
            Self::NumpadAdd => "numpad-add",
            Self::NumpadSubtract => "numpad-subtract",
            Self::NumpadMultiply => "numpad-multiply",
            Self::NumpadDivide => "numpad-divide",
            Self::NumpadDecimal => "numpad-decimal",
            Self::NumpadEnter => "numpad-enter",
            Self::NumpadEqual => "numpad-equal",
            Self::NumLock => "num-lock",
            Self::CapsLock => "caps-lock",
            Self::ScrollLock => "scroll-lock",
            Self::PrintScreen => "print-screen",
            Self::Pause => "pause",
            Self::SuperLeft => "super-left",
            Self::SuperRight => "super-right",
            Self::ContextMenu => "context-menu",
            Self::F13 => "f13",
            Self::F14 => "f14",
            Self::F15 => "f15",
            Self::F16 => "f16",
            Self::F17 => "f17",
            Self::F18 => "f18",
            Self::F19 => "f19",
            Self::F20 => "f20",
            Self::F21 => "f21",
            Self::F22 => "f22",
            Self::F23 => "f23",
            Self::F24 => "f24",
            Self::IntlBackslash => "intl-backslash",
            Self::IntlRo => "intl-ro",
            Self::IntlYen => "intl-yen",
            Self::Unidentified => "unidentified",
        }
    }

    /// The key written under this name, or `None` if no key is.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|key| key.name() == name)
    }

    /// The format version this name first appeared in.
    ///
    /// The reader holds a file to it: a version-2 file carrying a
    /// version-3 name is lying to every version-2 reader it names, so
    /// the one reader able to notice refuses rather than laundering it
    /// — the same rule the touch words established.
    #[must_use]
    pub const fn introduced(self) -> u32 {
        match self {
            Self::Escape
            | Self::Space
            | Self::Enter
            | Self::Tab
            | Self::Backspace
            | Self::Delete
            | Self::Home
            | Self::End
            | Self::ArrowUp
            | Self::ArrowDown
            | Self::ArrowLeft
            | Self::ArrowRight
            | Self::KeyW
            | Self::KeyA
            | Self::KeyS
            | Self::KeyD
            | Self::Unidentified => 1,
            Self::Numpad0
            | Self::Numpad1
            | Self::Numpad2
            | Self::Numpad3
            | Self::Numpad4
            | Self::Numpad5
            | Self::Numpad6
            | Self::Numpad7
            | Self::Numpad8
            | Self::Numpad9
            | Self::NumpadAdd
            | Self::NumpadSubtract
            | Self::NumpadMultiply
            | Self::NumpadDivide
            | Self::NumpadDecimal
            | Self::NumpadEnter
            | Self::NumpadEqual
            | Self::NumLock
            | Self::CapsLock
            | Self::ScrollLock
            | Self::PrintScreen
            | Self::Pause
            | Self::SuperLeft
            | Self::SuperRight
            | Self::ContextMenu
            | Self::F13
            | Self::F14
            | Self::F15
            | Self::F16
            | Self::F17
            | Self::F18
            | Self::F19
            | Self::F20
            | Self::F21
            | Self::F22
            | Self::F23
            | Self::F24
            | Self::IntlBackslash
            | Self::IntlRo
            | Self::IntlYen => 4,
            // Every other name is the version-3 widening. Listed by what
            // it is not, because the two lists above are the short ones;
            // a key added later belongs in a list of its own version, and
            // `every_key_is_held_to_the_version_that_named_it` stops at it
            // until it has one.
            _ => 3,
        }
    }
}

/// A pointer button: the five named ones, or a native button by its index.
///
/// Closed for the same reason as [`TraceKey`], and adding a name here
/// bumps [`FORMAT_VERSION`](crate::FORMAT_VERSION) for the same reason
/// too. A native button needs no new name — it is written by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    /// A native button by its operating-system index — distinct from the
    /// named variants above, and never aliased onto one.
    Other(u16),
}

impl TraceButton {
    /// The five named buttons, in the order the format documents them.
    pub const NAMED: &'static [Self] = &[
        Self::Left,
        Self::Right,
        Self::Middle,
        Self::Back,
        Self::Forward,
    ];

    /// The button written under this name, or `None` if no *named* button
    /// is. A native index is spelled `other:<index>` and is read by the
    /// parser, which owns the number.
    ///
    /// The comparison goes through the writer's own text rather than a
    /// second table. The allocation is deliberate and paid on a handful of
    /// lines per file: it buys the guarantee that a button reads back
    /// exactly as it was written, because there is only one place where
    /// the two could disagree and it is the same place.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::NAMED
            .iter()
            .copied()
            .find(|button| button.to_string() == name)
    }
}

impl fmt::Display for TraceButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Left => f.write_str("left"),
            Self::Right => f.write_str("right"),
            Self::Middle => f.write_str("middle"),
            Self::Back => f.write_str("back"),
            Self::Forward => f.write_str("forward"),
            Self::Other(index) => write!(f, "{OTHER_BUTTON}{index}"),
        }
    }
}

/// One thing that happened, in the codec's own vocabulary.
///
/// One variant per line the format defines — counted by the writer's
/// exhaustive match, not by a number here, which went stale twice — and
/// the names match the windowing layer's event names so that the
/// conversion in an application reads as a rename rather than as a
/// translation. Plain data throughout: no method here interprets an
/// event, because what an event *means* belongs to the application
/// replaying it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceEvent {
    Key {
        code: TraceKey,
        pressed: bool,
        /// The operating system's auto-repeat, preserved rather than
        /// filtered: whether a repeat counts is the application's rule.
        repeat: bool,
    },
    PointerMoved {
        x: FiniteF64,
        y: FiniteF64,
    },
    /// Raw pointer movement since the last such event.
    ///
    /// Not a position, and not comparable with [`Self::PointerMoved`]'s
    /// coordinates: the platform reports these in its own scale, and the
    /// only sound use is as a delta. Recorded because a session driven by
    /// mouse look is not reproducible without it.
    PointerMotion {
        /// Rightward movement.
        dx: FiniteF64,
        /// Downward movement.
        dy: FiniteF64,
    },
    PointerButton {
        button: TraceButton,
        pressed: bool,
    },
    Wheel {
        dx: FiniteF32,
        dy: FiniteF32,
    },
    Focused(bool),
    /// One character typed, as a Unicode scalar value.
    ///
    /// Recorded as a scalar rather than as the key that produced it,
    /// because the key is not recoverable and not what a replay needs:
    /// a run that typed an address must type the same address, whatever
    /// layout the recording machine had.
    TextEntered {
        /// The scalar. Validated on the way in, so a trace cannot carry
        /// a surrogate or an out-of-range value.
        ch: u32,
    },
    Resized {
        width: u32,
        height: u32,
    },
    ScaleFactorChanged {
        scale: FiniteF64,
    },
    RedrawRequested,
    CloseRequested,
    /// A finger touched the screen, moved on it, or left it.
    Touch {
        /// Which finger, unique while it stays in contact.
        finger: u64,
        phase: TraceTouchPhase,
        x: FiniteF64,
        y: FiniteF64,
    },
    /// The pointer left the window, so its last position no longer says
    /// where it is. Written `leave`, from format version 4.
    CursorLeft,
}

/// Where in its life a touch is, by the word the format writes it under.
///
/// Closed for the same reason as [`TraceKey`], and adding a word here
/// bumps [`FORMAT_VERSION`](crate::FORMAT_VERSION) for the same reason
/// too. `Cancelled` is deliberately not `Ended` wearing another name:
/// the system took the gesture away and nothing completed, and a replay
/// that folded the two would complete presses the session never did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceTouchPhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

impl TraceTouchPhase {
    /// Every phase, in the order the format documents them. The parser
    /// reads this table rather than carrying a second one — the
    /// [`TraceKey`] arrangement, for the same reason.
    pub const ALL: &'static [Self] = &[Self::Started, Self::Moved, Self::Ended, Self::Cancelled];

    /// The text this phase is written as.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Started => TOUCH_START,
            Self::Moved => TOUCH_MOVE,
            Self::Ended => TOUCH_END,
            Self::Cancelled => TOUCH_CANCEL,
        }
    }

    /// The phase written under this name, or `None` if no phase is.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|phase| phase.name() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::{FiniteF32, FiniteF64, TraceButton, TraceEvent, TraceKey};

    /// Values are compared as bit patterns here, never with `==`: this
    /// crate's whole position on floats is that the pattern is the value,
    /// and a test that used float equality would be asserting something
    /// weaker than what it means to assert.
    #[test]
    fn a_finite_double_round_trips_through_its_bit_pattern() {
        let one_and_a_half = FiniteF64::new(1.5).unwrap();
        assert_eq!(one_and_a_half.bits(), 0x3ff8_0000_0000_0000);
        assert_eq!(one_and_a_half.value().to_bits(), 1.5_f64.to_bits());
        assert_eq!(
            FiniteF64::from_bits(0x3ff8_0000_0000_0000),
            Some(one_and_a_half)
        );
    }

    #[test]
    fn a_finite_single_round_trips_through_its_bit_pattern() {
        let one = FiniteF32::new(1.0).unwrap();
        assert_eq!(one.bits(), 0x3f80_0000);
        assert_eq!(one.value().to_bits(), 1.0_f32.to_bits());
        assert_eq!(FiniteF32::from_bits(0x3f80_0000), Some(one));
    }

    /// The two zeros are different bytes and therefore different traces.
    /// A codec that compared values rather than patterns would lose the
    /// distinction silently.
    #[test]
    fn the_two_zeros_are_different_patterns() {
        assert_ne!(FiniteF64::new(0.0), FiniteF64::new(-0.0));
        assert_ne!(FiniteF32::new(0.0), FiniteF32::new(-0.0));
    }

    #[test]
    fn no_infinity_and_no_not_a_number_can_be_constructed() {
        assert_eq!(FiniteF64::new(f64::INFINITY), None);
        assert_eq!(FiniteF64::new(f64::NEG_INFINITY), None);
        assert_eq!(FiniteF64::new(f64::NAN), None);
        assert_eq!(FiniteF32::new(f32::INFINITY), None);
        assert_eq!(FiniteF32::new(f32::NEG_INFINITY), None);
        assert_eq!(FiniteF32::new(f32::NAN), None);
        // The largest finite values sit immediately below the rejected
        // exponent, so the boundary is tested from the legal side too.
        assert!(FiniteF64::new(f64::MAX).is_some());
        assert!(FiniteF32::new(f32::MAX).is_some());
    }

    /// A signalling `NaN` — one whose payload has the quiet bit clear —
    /// is rejected by the same exponent test, with no float touched.
    #[test]
    fn a_signalling_pattern_is_rejected_too() {
        assert_eq!(FiniteF64::from_bits(0x7ff0_0000_0000_0001), None);
        assert_eq!(FiniteF32::from_bits(0x7f80_0001), None);
    }

    #[test]
    fn the_hex_width_is_the_width_of_the_type() {
        assert_eq!(FiniteF64::HEX_DIGITS, 16);
        assert_eq!(FiniteF32::HEX_DIGITS, 8);
    }

    /// The count is the tripwire behind the table: adding a key without
    /// adding it here leaves the parser unable to read what the writer
    /// emits, and this is what says so.
    #[test]
    fn every_key_has_a_unique_name_that_reads_back() {
        assert_eq!(TraceKey::ALL.len(), 121);
        for key in TraceKey::ALL {
            assert_eq!(TraceKey::from_name(key.name()), Some(*key));
        }
        // Two keys sharing a name would make the lookup above find the
        // first of them for both, so uniqueness is checked directly
        // rather than left to a round trip that would hide it.
        let mut names: Vec<&str> = TraceKey::ALL.iter().map(|key| key.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TraceKey::ALL.len(), "two keys share a name");
    }

    /// The per-version counts are the tripwire behind `introduced`'s
    /// fallback arm: a key added later and left to fall into it would be
    /// accepted under a version-3 claim — the laundering the gate exists
    /// to stop — and this count is what notices.
    #[test]
    fn every_key_is_held_to_the_version_that_named_it() {
        let count = |version| {
            TraceKey::ALL
                .iter()
                .filter(|key| key.introduced() == version)
                .count()
        };
        assert_eq!(count(1), 17);
        assert_eq!(count(3), 64);
        assert_eq!(count(4), 40);
        assert_eq!(TraceKey::Numpad0.introduced(), 4);
        assert_eq!(TraceKey::IntlYen.introduced(), 4);
        assert_eq!(TraceKey::Backquote.introduced(), 3);
        assert_eq!(TraceKey::Unidentified.introduced(), 1);
        assert!(
            TraceKey::ALL
                .iter()
                .all(|key| key.introduced() <= crate::FORMAT_VERSION),
            "a key newer than the format that names it"
        );
    }

    #[test]
    fn an_unknown_key_name_names_nothing() {
        assert_eq!(TraceKey::from_name("meta"), None);
        assert_eq!(TraceKey::from_name(""), None);
        // The state words a key line already uses are not key names.
        assert_eq!(TraceKey::from_name("down"), None);
    }

    /// The phase table's tripwire, the key table's twin: four phases,
    /// unique names, each reading back as itself.
    #[test]
    fn every_touch_phase_has_a_unique_name_that_reads_back() {
        use super::TraceTouchPhase;
        assert_eq!(TraceTouchPhase::ALL.len(), 4);
        for phase in TraceTouchPhase::ALL {
            assert_eq!(TraceTouchPhase::from_name(phase.name()), Some(*phase));
        }
        let mut names: Vec<&str> = TraceTouchPhase::ALL.iter().map(|p| p.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            TraceTouchPhase::ALL.len(),
            "two phases share a name"
        );
        // The key line's state words are not phase words, and an unknown
        // word names nothing.
        assert_eq!(TraceTouchPhase::from_name("down"), None);
        assert_eq!(TraceTouchPhase::from_name("hover"), None);
        assert_eq!(TraceTouchPhase::from_name(""), None);
    }

    #[test]
    fn every_named_button_writes_and_reads_back_as_itself() {
        assert_eq!(TraceButton::NAMED.len(), 5);
        for button in TraceButton::NAMED {
            assert_eq!(TraceButton::from_name(&button.to_string()), Some(*button));
        }
        assert_eq!(TraceButton::Left.to_string(), "left");
        assert_eq!(TraceButton::Right.to_string(), "right");
        assert_eq!(TraceButton::Middle.to_string(), "middle");
        assert_eq!(TraceButton::Back.to_string(), "back");
        assert_eq!(TraceButton::Forward.to_string(), "forward");
    }

    /// A native index is written by the same `Display` and is *not* a
    /// name: the parser owns the number, so looking it up as a name finds
    /// nothing.
    #[test]
    fn a_native_button_is_written_behind_its_prefix() {
        assert_eq!(TraceButton::Other(7).to_string(), "other:7");
        assert_eq!(TraceButton::Other(u16::MAX).to_string(), "other:65535");
        assert_eq!(TraceButton::from_name("other:7"), None);
        assert_eq!(TraceButton::from_name("other"), None);
    }

    /// The vocabulary is plain data: two events built the same way are
    /// the same event, and every variant says what it is when printed.
    #[test]
    fn events_are_comparable_and_printable_plain_data() {
        let event = TraceEvent::Key {
            code: TraceKey::Space,
            pressed: true,
            repeat: false,
        };
        assert_eq!(event, event);
        assert_ne!(event, TraceEvent::CloseRequested);
        assert!(format!("{event:?}").contains("Space"));
        assert!(format!("{:?}", TraceKey::KeyW).contains("KeyW"));
        assert!(format!("{:?}", TraceButton::Other(3)).contains('3'));
        assert!(format!("{:?}", FiniteF64::new(2.0)).contains("FiniteF64"));
        assert!(format!("{:?}", FiniteF32::new(2.0)).contains("FiniteF32"));
    }
}
