//! The gamepad vocabulary: the standard layout, as plain data.
//!
//! One layout for every controller. A backend that reads a device maps
//! whatever the hardware calls its controls onto these names, so a
//! binding written against `South` means the bottom face button on every
//! pad a player might own.
//!
//! # Conventions
//!
//! - **Face buttons are named by position**, not by label: `South` is the
//!   bottom one whatever letter or shape is printed on it.
//! - **Stick axes run from -1 to 1**; +X is right and **+Y is up**, the
//!   direction a player pushes to go forward.
//! - **Triggers are axes from 0 to 1** and nothing else. Whether a
//!   half-pulled trigger counts as "pressed" is a threshold, and the
//!   threshold belongs to whoever binds it.
//! - **Motor strengths are 0 to 65535.** The low-frequency motor is the
//!   heavy one (usually in the left grip), the high-frequency motor the
//!   light one.

/// Which controller, by slot.
///
/// A slot is a seat, not a serial number: the first pad to connect takes
/// the lowest free slot and keeps it until it disconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GamepadId(pub u8);

impl GamepadId {
    /// The slot as an index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A digital control of the standard layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GamepadButton {
    /// Bottom face button.
    South,
    /// Right face button.
    East,
    /// Left face button.
    West,
    /// Top face button.
    North,
    /// Left shoulder button, above the trigger.
    LeftBumper,
    /// Right shoulder button, above the trigger.
    RightBumper,
    /// Pressing the left stick in.
    LeftStick,
    /// Pressing the right stick in.
    RightStick,
    /// Directional pad, up.
    DpadUp,
    /// Directional pad, down.
    DpadDown,
    /// Directional pad, left.
    DpadLeft,
    /// Directional pad, right.
    DpadRight,
    /// The right-hand menu button.
    Start,
    /// The left-hand menu button.
    Select,
    /// The system button in the middle. Many backends never report it.
    Guide,
}

impl GamepadButton {
    /// Every button, in declaration order — the order of [`Self::index`].
    pub const ALL: [Self; 15] = [
        Self::South,
        Self::East,
        Self::West,
        Self::North,
        Self::LeftBumper,
        Self::RightBumper,
        Self::LeftStick,
        Self::RightStick,
        Self::DpadUp,
        Self::DpadDown,
        Self::DpadLeft,
        Self::DpadRight,
        Self::Start,
        Self::Select,
        Self::Guide,
    ];

    /// Position in [`Self::ALL`], stable within a build.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// This button's bit in a button set: `1 << index`.
    #[must_use]
    pub const fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// An analog control of the standard layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GamepadAxis {
    /// Left stick, -1 (left) to 1 (right).
    LeftStickX,
    /// Left stick, -1 (down) to 1 (up).
    LeftStickY,
    /// Right stick, -1 (left) to 1 (right).
    RightStickX,
    /// Right stick, -1 (down) to 1 (up).
    RightStickY,
    /// Left trigger, 0 (released) to 1 (fully pulled).
    LeftTrigger,
    /// Right trigger, 0 (released) to 1 (fully pulled).
    RightTrigger,
}

impl GamepadAxis {
    /// Every axis, in declaration order — the order of [`Self::index`].
    pub const ALL: [Self; 6] = [
        Self::LeftStickX,
        Self::LeftStickY,
        Self::RightStickX,
        Self::RightStickY,
        Self::LeftTrigger,
        Self::RightTrigger,
    ];

    /// Position in [`Self::ALL`], stable within a build.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Whether this is a trigger (0 to 1) rather than a stick axis (-1 to 1).
    #[must_use]
    pub const fn is_trigger(self) -> bool {
        matches!(self, Self::LeftTrigger | Self::RightTrigger)
    }
}

/// What a connected controller can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GamepadInfo {
    /// Whether it has rumble motors the backend can drive.
    pub rumble: bool,
    /// Whether it reports being wireless.
    pub wireless: bool,
}

/// How much charge a controller's battery has, as coarsely as controllers
/// report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BatteryLevel {
    /// About to stop working.
    Empty,
    /// Worth warning the player about.
    Low,
    /// Somewhere in the middle.
    Medium,
    /// Charged.
    Full,
}

/// How a controller is powered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadPower {
    /// The backend cannot tell, or no controller is in the slot.
    Unknown,
    /// Powered by its cable; there is no battery to run down.
    Wired,
    /// Running on a battery at this level.
    Battery(BatteryLevel),
}

/// Something a controller did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GamepadEvent {
    /// A controller appeared in a slot.
    Connected {
        /// The slot it took.
        pad: GamepadId,
        /// What it can do.
        info: GamepadInfo,
    },
    /// The controller in a slot went away. Every button it held is
    /// released and every axis is at rest; no further event says so.
    Disconnected {
        /// The slot it left.
        pad: GamepadId,
    },
    /// A button changed state.
    Button {
        /// Which controller.
        pad: GamepadId,
        /// Which button.
        button: GamepadButton,
        /// Down (`true`) or up.
        pressed: bool,
    },
    /// An axis moved.
    Axis {
        /// Which controller.
        pad: GamepadId,
        /// Which axis.
        axis: GamepadAxis,
        /// Sticks: -1 to 1. Triggers: 0 to 1. Raw: no dead zone applied.
        value: f32,
    },
}

impl GamepadEvent {
    /// The controller this event is about.
    #[must_use]
    pub const fn pad(&self) -> GamepadId {
        match self {
            Self::Connected { pad, .. }
            | Self::Disconnected { pad }
            | Self::Button { pad, .. }
            | Self::Axis { pad, .. } => *pad,
        }
    }
}

/// A request to run a controller's rumble motors.
///
/// A level and a lifetime rather than a start and a stop: a request that
/// expires by itself cannot leave a motor running when whoever asked for
/// it is paused, crashes, or simply forgets. A new request for the same
/// pad replaces the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RumbleRequest {
    /// Which controller.
    pub pad: GamepadId,
    /// Low-frequency (heavy) motor strength, 0 to 65535.
    pub low: u16,
    /// High-frequency (light) motor strength, 0 to 65535.
    pub high: u16,
    /// How long to run for, in milliseconds. Nought stops both motors now.
    pub duration_ms: u32,
}

impl RumbleRequest {
    /// Stop both motors of `pad` now.
    #[must_use]
    pub const fn stop(pad: GamepadId) -> Self {
        Self {
            pad,
            low: 0,
            high: 0,
            duration_ms: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BatteryLevel, GamepadAxis, GamepadButton, GamepadEvent, GamepadId, GamepadInfo,
        GamepadPower, RumbleRequest,
    };

    /// The slot converts to the index a table is addressed by.
    #[test]
    fn a_slot_is_its_own_index() {
        assert_eq!(GamepadId(0).index(), 0);
        assert_eq!(GamepadId(3).index(), 3);
    }

    /// Buttons are numbered in declaration order and each owns one bit,
    /// so a button set fits in a `u32`.
    #[test]
    fn button_indices_follow_all_and_bits_are_distinct() {
        let mut seen = 0u32;
        for (position, button) in GamepadButton::ALL.into_iter().enumerate() {
            assert_eq!(button.index(), position);
            assert_eq!(button.bit(), 1 << position);
            assert_eq!(seen & button.bit(), 0, "{button:?} shares a bit");
            seen |= button.bit();
        }
        assert_eq!(seen, (1 << GamepadButton::ALL.len()) - 1);
    }

    /// Axes are numbered in declaration order; only the two triggers are
    /// 0-to-1 axes.
    #[test]
    fn axis_indices_follow_all_and_only_triggers_are_triggers() {
        for (position, axis) in GamepadAxis::ALL.into_iter().enumerate() {
            assert_eq!(axis.index(), position);
        }
        let triggers: Vec<_> = GamepadAxis::ALL
            .into_iter()
            .filter(|axis| axis.is_trigger())
            .collect();
        assert_eq!(
            triggers,
            [GamepadAxis::LeftTrigger, GamepadAxis::RightTrigger]
        );
    }

    /// Every event reports the controller it is about, whatever its kind.
    #[test]
    fn every_event_names_its_pad() {
        let pad = GamepadId(2);
        let events = [
            GamepadEvent::Connected {
                pad,
                info: GamepadInfo::default(),
            },
            GamepadEvent::Disconnected { pad },
            GamepadEvent::Button {
                pad,
                button: GamepadButton::South,
                pressed: true,
            },
            GamepadEvent::Axis {
                pad,
                axis: GamepadAxis::LeftStickX,
                value: 0.5,
            },
        ];
        for event in events {
            assert_eq!(event.pad(), pad, "{event:?}");
        }
    }

    /// A stop request silences both motors at once and names the pad.
    #[test]
    fn a_stop_request_zeroes_both_motors_and_the_duration() {
        assert_eq!(
            RumbleRequest::stop(GamepadId(1)),
            RumbleRequest {
                pad: GamepadId(1),
                low: 0,
                high: 0,
                duration_ms: 0,
            }
        );
    }

    /// Battery levels order from empty to full, and the default capabilities
    /// claim nothing.
    #[test]
    fn battery_levels_order_and_default_info_claims_nothing() {
        assert!(BatteryLevel::Empty < BatteryLevel::Low);
        assert!(BatteryLevel::Low < BatteryLevel::Medium);
        assert!(BatteryLevel::Medium < BatteryLevel::Full);
        let info = GamepadInfo::default();
        assert!(!info.rumble && !info.wireless);
        assert_ne!(
            GamepadPower::Wired,
            GamepadPower::Battery(BatteryLevel::Full)
        );
    }
}
