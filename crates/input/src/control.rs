//! Physical controls: the things a binding can name.

use core::fmt;

use renew_event::{GamepadAxis, GamepadButton, KeyCode, PointerButton};

/// One physical control on some device.
///
/// A control has a value each tick. Digital controls are nought or one;
/// stick axes run from -1 to 1, triggers from 0 to 1; pointer motion and
/// the wheel are how far they moved during the tick and have no bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Control {
    /// A physical key.
    Key(KeyCode),
    /// A mouse button.
    Mouse(PointerButton),
    /// Raw pointer motion this tick, rightward, in device counts.
    MotionX,
    /// Raw pointer motion this tick, **downward**, in device counts.
    MotionY,
    /// Horizontal scroll this tick, in the window's wheel units.
    WheelX,
    /// Vertical scroll this tick, in the window's wheel units: sixteen
    /// for one notch of an ordinary wheel, pixels for a touchpad.
    WheelY,
    /// Where the pointer is in the window, from its left edge, in
    /// physical pixels. A position, not a movement: it keeps its value
    /// between ticks.
    PointerX,
    /// Where the pointer is in the window, **down** from its top edge,
    /// in physical pixels.
    PointerY,
    /// A controller button.
    Pad(GamepadButton),
    /// A controller axis, whole: sticks -1 to 1 (+Y up), triggers 0 to 1.
    Axis(GamepadAxis),
    /// The positive half of a controller axis as its own 0 to 1 control:
    /// "stick pushed right", "stick pushed up".
    AxisPositive(GamepadAxis),
    /// The negative half of a controller axis as its own 0 to 1 control:
    /// "stick pushed left", "stick pushed down".
    AxisNegative(GamepadAxis),
    /// The wheel turned up (away from the user), as a button: **each
    /// notch is one press and release**, shown one per tick like a key
    /// tapped several times between ticks, so three quick notches fire a
    /// `Press` binding three times. A notch is 16 units of
    /// `WindowEvent::Wheel` (one line of a stepped wheel); smaller deltas
    /// add up to one. What "next weapon on wheel up" binds; for how far
    /// the wheel turned, bind [`WheelY`](Self::WheelY).
    WheelUp,
    /// The wheel turned down (toward the user), one press per notch, as
    /// [`WheelUp`](Self::WheelUp).
    WheelDown,
    /// Nothing: a part a player has left unbound. Always nought, never
    /// pressed, read by no device. Text form `none`.
    Unbound,
}

/// Which family of device a control lives on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ControlDevice {
    /// The keyboard.
    Keyboard,
    /// The mouse: buttons, motion and wheel.
    Mouse,
    /// A game controller.
    Pad,
    /// No device: [`Control::Unbound`].
    None,
}

impl Control {
    /// The family of device this control lives on.
    #[must_use]
    pub const fn device(self) -> ControlDevice {
        match self {
            Self::Key(_) => ControlDevice::Keyboard,
            Self::Mouse(_)
            | Self::MotionX
            | Self::MotionY
            | Self::WheelX
            | Self::WheelY
            | Self::PointerX
            | Self::PointerY
            | Self::WheelUp
            | Self::WheelDown => ControlDevice::Mouse,
            Self::Pad(_) | Self::Axis(_) | Self::AxisPositive(_) | Self::AxisNegative(_) => {
                ControlDevice::Pad
            }
            Self::Unbound => ControlDevice::None,
        }
    }

    /// Whether this control and `other` read the same physical input, in
    /// whole or in part: equal controls, or a controller axis and one of
    /// its halves (`Axis(x)` overlaps `AxisPositive(x)` and
    /// `AxisNegative(x)`; the two halves do not overlap each other), or
    /// the vertical wheel and one of its directions. [`Control::Unbound`]
    /// overlaps nothing, itself included.
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Self::Unbound, _) | (_, Self::Unbound) => false,
            (Self::Axis(a), Self::AxisPositive(b) | Self::AxisNegative(b))
            | (Self::AxisPositive(a) | Self::AxisNegative(a), Self::Axis(b)) => a == b,
            (Self::WheelY, Self::WheelUp | Self::WheelDown)
            | (Self::WheelUp | Self::WheelDown, Self::WheelY) => true,
            _ => self == other,
        }
    }

    /// Whether this control is on or off with nothing in between.
    #[must_use]
    pub const fn is_digital(self) -> bool {
        matches!(self, Self::Key(_) | Self::Mouse(_) | Self::Pad(_))
    }
}

/// One of a controller's two sticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stick {
    /// The left stick.
    Left,
    /// The right stick.
    Right,
}

impl Stick {
    /// The stick's horizontal and vertical axes.
    #[must_use]
    pub const fn axes(self) -> (GamepadAxis, GamepadAxis) {
        match self {
            Self::Left => (GamepadAxis::LeftStickX, GamepadAxis::LeftStickY),
            Self::Right => (GamepadAxis::RightStickX, GamepadAxis::RightStickY),
        }
    }
}

/// Generates the key-name table in both directions from one list. The
/// match has no wildcard, so a key added to the vocabulary does not build
/// until it has a name here — a binding file can then always spell it.
macro_rules! key_names {
    ($($name:ident),* $(,)?) => {
        /// Every key and the name a binding file spells it with.
        const KEY_NAMES: &[(KeyCode, &str)] = &[$((KeyCode::$name, stringify!($name))),*];

        /// The name a binding file spells `code` with.
        const fn key_name(code: KeyCode) -> &'static str {
            match code {
                $(KeyCode::$name => stringify!($name)),*
            }
        }
    };
}

key_names!(
    Escape,
    Space,
    Enter,
    Tab,
    Backspace,
    Delete,
    Home,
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
    Unidentified,
);

/// Every key a binding can name, in a fixed order.
///
/// [`KeyCode::Unidentified`] is left out: it is the one value every key
/// outside the vocabulary arrives as, so a binding to it would fire for
/// all of them alike.
pub(crate) fn all_keys() -> impl Iterator<Item = KeyCode> {
    KEY_NAMES
        .iter()
        .map(|(code, _)| *code)
        .filter(|code| bindable_key(*code))
}

/// Whether a binding can name `code`: every key but
/// [`KeyCode::Unidentified`].
pub(crate) const fn bindable_key(code: KeyCode) -> bool {
    !matches!(code, KeyCode::Unidentified)
}

const fn button_name(button: GamepadButton) -> &'static str {
    match button {
        GamepadButton::South => "South",
        GamepadButton::East => "East",
        GamepadButton::West => "West",
        GamepadButton::North => "North",
        GamepadButton::LeftBumper => "LeftBumper",
        GamepadButton::RightBumper => "RightBumper",
        GamepadButton::LeftStick => "LeftStick",
        GamepadButton::RightStick => "RightStick",
        GamepadButton::DpadUp => "DpadUp",
        GamepadButton::DpadDown => "DpadDown",
        GamepadButton::DpadLeft => "DpadLeft",
        GamepadButton::DpadRight => "DpadRight",
        GamepadButton::Start => "Start",
        GamepadButton::Select => "Select",
        GamepadButton::Guide => "Guide",
    }
}

const fn axis_name(axis: GamepadAxis) -> &'static str {
    match axis {
        GamepadAxis::LeftStickX => "LeftStickX",
        GamepadAxis::LeftStickY => "LeftStickY",
        GamepadAxis::RightStickX => "RightStickX",
        GamepadAxis::RightStickY => "RightStickY",
        GamepadAxis::LeftTrigger => "LeftTrigger",
        GamepadAxis::RightTrigger => "RightTrigger",
    }
}

fn parse_axis(name: &str) -> Option<GamepadAxis> {
    GamepadAxis::ALL
        .into_iter()
        .find(|axis| axis_name(*axis) == name)
}

/// The text form: a device family, a colon, and the control's name —
/// `key:Space`, `mouse:Left`, `motion:x`, `wheel:y`, `wheel:up`, `pointer:x`,
/// `pad:South`, `axis:LeftStickX`, `axis+:LeftStickY`, `axis-:LeftStickY` —
/// or `none` for an unbound part.
impl fmt::Display for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(code) => write!(f, "key:{}", key_name(*code)),
            Self::Mouse(PointerButton::Left) => write!(f, "mouse:Left"),
            Self::Mouse(PointerButton::Right) => write!(f, "mouse:Right"),
            Self::Mouse(PointerButton::Middle) => write!(f, "mouse:Middle"),
            Self::Mouse(PointerButton::Back) => write!(f, "mouse:Back"),
            Self::Mouse(PointerButton::Forward) => write!(f, "mouse:Forward"),
            Self::Mouse(PointerButton::Other(index)) => write!(f, "mouse:Other{index}"),
            Self::MotionX => write!(f, "motion:x"),
            Self::MotionY => write!(f, "motion:y"),
            Self::WheelX => write!(f, "wheel:x"),
            Self::WheelY => write!(f, "wheel:y"),
            Self::PointerX => write!(f, "pointer:x"),
            Self::PointerY => write!(f, "pointer:y"),
            Self::Pad(button) => write!(f, "pad:{}", button_name(*button)),
            Self::Axis(axis) => write!(f, "axis:{}", axis_name(*axis)),
            Self::AxisPositive(axis) => write!(f, "axis+:{}", axis_name(*axis)),
            Self::AxisNegative(axis) => write!(f, "axis-:{}", axis_name(*axis)),
            Self::WheelUp => write!(f, "wheel:up"),
            Self::WheelDown => write!(f, "wheel:down"),
            Self::Unbound => write!(f, "none"),
        }
    }
}

impl Control {
    /// Read the text form [`Display`](fmt::Display) writes. `None` for
    /// anything else, and for `key:Unidentified`, which names no one key.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text == "none" {
            return Some(Self::Unbound);
        }
        let (family, name) = text.split_once(':')?;
        match family {
            "key" => KEY_NAMES
                .iter()
                .find(|(code, known)| *known == name && bindable_key(*code))
                .map(|(code, _)| Self::Key(*code)),
            "mouse" => {
                let button = match name {
                    "Left" => PointerButton::Left,
                    "Right" => PointerButton::Right,
                    "Middle" => PointerButton::Middle,
                    "Back" => PointerButton::Back,
                    "Forward" => PointerButton::Forward,
                    other => PointerButton::Other(other.strip_prefix("Other")?.parse().ok()?),
                };
                Some(Self::Mouse(button))
            }
            "motion" => match name {
                "x" => Some(Self::MotionX),
                "y" => Some(Self::MotionY),
                _ => None,
            },
            "wheel" => match name {
                "x" => Some(Self::WheelX),
                "y" => Some(Self::WheelY),
                "up" => Some(Self::WheelUp),
                "down" => Some(Self::WheelDown),
                _ => None,
            },
            "pointer" => match name {
                "x" => Some(Self::PointerX),
                "y" => Some(Self::PointerY),
                _ => None,
            },
            "pad" => GamepadButton::ALL
                .into_iter()
                .find(|button| button_name(*button) == name)
                .map(Self::Pad),
            "axis" => parse_axis(name).map(Self::Axis),
            "axis+" => parse_axis(name).map(Self::AxisPositive),
            "axis-" => parse_axis(name).map(Self::AxisNegative),
            _ => None,
        }
    }
}

impl crate::digest::Digest for Control {
    fn feed(&self, hasher: &mut crate::digest::Fnv) {
        match self {
            Self::Key(code) => {
                hasher.tag(0);
                code.feed(hasher);
            }
            Self::Mouse(button) => {
                hasher.tag(1);
                button.feed(hasher);
            }
            Self::MotionX => hasher.tag(2),
            Self::MotionY => hasher.tag(3),
            Self::WheelX => hasher.tag(4),
            Self::WheelY => hasher.tag(5),
            Self::PointerX => hasher.tag(6),
            Self::PointerY => hasher.tag(7),
            Self::Pad(button) => {
                hasher.tag(8);
                button.feed(hasher);
            }
            Self::Axis(axis) => {
                hasher.tag(9);
                axis.feed(hasher);
            }
            Self::AxisPositive(axis) => {
                hasher.tag(10);
                axis.feed(hasher);
            }
            Self::AxisNegative(axis) => {
                hasher.tag(11);
                axis.feed(hasher);
            }
            Self::WheelUp => hasher.tag(12),
            Self::WheelDown => hasher.tag(13),
            Self::Unbound => hasher.tag(14),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_reads_back_from_its_own_text() {
        let mut controls = vec![
            Control::Mouse(PointerButton::Left),
            Control::Mouse(PointerButton::Forward),
            Control::Mouse(PointerButton::Other(7)),
            Control::MotionX,
            Control::MotionY,
            Control::WheelX,
            Control::WheelY,
            Control::PointerX,
            Control::PointerY,
            Control::WheelUp,
            Control::WheelDown,
            Control::Unbound,
        ];
        controls.extend(all_keys().map(Control::Key));
        controls.extend(GamepadButton::ALL.into_iter().map(Control::Pad));
        for axis in GamepadAxis::ALL {
            controls.extend([
                Control::Axis(axis),
                Control::AxisPositive(axis),
                Control::AxisNegative(axis),
            ]);
        }
        for control in controls {
            let text = control.to_string();
            assert_eq!(Control::parse(&text), Some(control), "{text}");
        }
        assert_eq!(Control::parse("key:NoSuchKey"), None);
        assert_eq!(Control::parse("key:Unidentified"), None);
        assert_eq!(
            Control::parse("key:Numpad7"),
            Some(Control::Key(KeyCode::Numpad7))
        );
        assert_eq!(Control::parse("Space"), None);
        assert_eq!(Control::parse("mouse:Other"), None);
    }

    #[test]
    fn an_axis_overlaps_its_halves_and_unbound_overlaps_nothing() {
        let x = GamepadAxis::LeftStickX;
        assert!(Control::Axis(x).overlaps(Control::AxisPositive(x)));
        assert!(Control::AxisNegative(x).overlaps(Control::Axis(x)));
        assert!(!Control::AxisNegative(x).overlaps(Control::AxisPositive(x)));
        assert!(!Control::Axis(x).overlaps(Control::Axis(GamepadAxis::LeftStickY)));
        assert!(Control::WheelY.overlaps(Control::WheelUp));
        assert!(!Control::Unbound.overlaps(Control::Unbound));
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::assert_all_distinct;

    #[test]
    fn every_pointer_button_reads_back_from_its_text() {
        for (button, text) in [
            (PointerButton::Left, "mouse:Left"),
            (PointerButton::Right, "mouse:Right"),
            (PointerButton::Middle, "mouse:Middle"),
            (PointerButton::Back, "mouse:Back"),
            (PointerButton::Forward, "mouse:Forward"),
            (PointerButton::Other(3), "mouse:Other3"),
        ] {
            assert_eq!(Control::Mouse(button).to_string(), text);
            assert_eq!(Control::parse(text), Some(Control::Mouse(button)));
        }
    }

    #[test]
    fn names_a_family_does_not_have_are_refused() {
        for text in [
            "motion:z",
            "wheel:left",
            "pointer:z",
            "pad:Nowhere",
            "axis:Nothing",
            "axis+:Nothing",
            "axis-:Nothing",
            "gizmo:x",
            "mouse:OtherX",
            "",
        ] {
            assert_eq!(Control::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_wheel_directions_belong_to_the_mouse_and_unbound_to_nothing() {
        assert_eq!(Control::WheelUp.device(), ControlDevice::Mouse);
        assert_eq!(Control::WheelDown.device(), ControlDevice::Mouse);
        assert_eq!(Control::PointerX.device(), ControlDevice::Mouse);
        assert_eq!(Control::Unbound.device(), ControlDevice::None);
        assert_eq!(
            Control::Key(KeyCode::Space).device(),
            ControlDevice::Keyboard
        );
        assert_eq!(
            Control::AxisNegative(GamepadAxis::LeftStickX).device(),
            ControlDevice::Pad
        );
    }

    #[test]
    fn every_kind_of_control_has_its_own_digest() {
        let axis = GamepadAxis::LeftStickX;
        assert_all_distinct(&[
            Control::Key(KeyCode::Space),
            Control::Mouse(PointerButton::Left),
            Control::MotionX,
            Control::MotionY,
            Control::WheelX,
            Control::WheelY,
            Control::PointerX,
            Control::PointerY,
            Control::Pad(GamepadButton::South),
            Control::Axis(axis),
            Control::AxisPositive(axis),
            Control::AxisNegative(axis),
            Control::WheelUp,
            Control::WheelDown,
            Control::Unbound,
        ]);
    }
}
