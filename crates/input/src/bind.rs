//! Bindings: which controls feed an action, and how.

use core::fmt;

use renew_event::{GamepadAxis, GamepadButton, KeyCode, PointerButton};

use crate::control::{Control, Stick};
use crate::digest::{Digest, Fnv};
use crate::interact::Interaction;
use crate::process::Processor;
use crate::q16::{HALF, milli};

/// The dead zone [`Bind::stick`] starts with: a radial zone from 0.125 to
/// 0.925, enough for the rest position of a worn stick. Platforms report
/// sticks raw, so without one the first binding a game writes drifts.
pub const STICK_DEAD_ZONE: Processor = Processor::RadialDeadZone {
    inner: milli(125),
    outer: milli(925),
};

/// The controls one binding reads and how they combine into a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    /// One control, as it is.
    Control(Control),
    /// Two controls as the ends of one axis: `positive - negative`.
    Axis1 {
        /// Pushes the value toward -1.
        negative: Control,
        /// Pushes the value toward 1.
        positive: Control,
    },
    /// Four controls as a two-dimensional vector:
    /// `(right - left, up - down)`.
    Axis2 {
        /// Pushes Y toward 1.
        up: Control,
        /// Pushes Y toward -1.
        down: Control,
        /// Pushes X toward -1.
        left: Control,
        /// Pushes X toward 1.
        right: Control,
    },
    /// Two analog controls as the components of a vector.
    Pair {
        /// The first component.
        x: Control,
        /// The second component.
        y: Control,
    },
}

/// One slot of a binding that a control can be put in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    /// The control of a [`Source::Control`].
    Main,
    /// [`Source::Axis1`]'s negative end.
    Negative,
    /// [`Source::Axis1`]'s positive end.
    Positive,
    /// [`Source::Axis2`]'s up.
    Up,
    /// [`Source::Axis2`]'s down.
    Down,
    /// [`Source::Axis2`]'s left.
    Left,
    /// [`Source::Axis2`]'s right.
    Right,
    /// [`Source::Pair`]'s first component.
    X,
    /// [`Source::Pair`]'s second component.
    Y,
}

impl Source {
    /// The parts this shape of source has, in a fixed order.
    #[must_use]
    pub const fn parts(&self) -> &'static [Part] {
        match self {
            Self::Control(_) => &[Part::Main],
            Self::Axis1 { .. } => &[Part::Negative, Part::Positive],
            Self::Axis2 { .. } => &[Part::Up, Part::Down, Part::Left, Part::Right],
            Self::Pair { .. } => &[Part::X, Part::Y],
        }
    }

    /// The control in `part`, if this shape has that part.
    #[must_use]
    pub const fn get(&self, part: Part) -> Option<Control> {
        match (self, part) {
            (Self::Control(control), Part::Main) => Some(*control),
            (Self::Axis1 { negative, .. }, Part::Negative) => Some(*negative),
            (Self::Axis1 { positive, .. }, Part::Positive) => Some(*positive),
            (Self::Axis2 { up, .. }, Part::Up) => Some(*up),
            (Self::Axis2 { down, .. }, Part::Down) => Some(*down),
            (Self::Axis2 { left, .. }, Part::Left) => Some(*left),
            (Self::Axis2 { right, .. }, Part::Right) => Some(*right),
            (Self::Pair { x, .. }, Part::X) => Some(*x),
            (Self::Pair { y, .. }, Part::Y) => Some(*y),
            _ => None,
        }
    }

    /// Put `control` in `part`. `false` if this shape has no such part.
    pub(crate) fn set(&mut self, part: Part, control: Control) -> bool {
        let ((Self::Control(slot), Part::Main)
        | (Self::Axis1 { negative: slot, .. }, Part::Negative)
        | (Self::Axis1 { positive: slot, .. }, Part::Positive)
        | (Self::Axis2 { up: slot, .. }, Part::Up)
        | (Self::Axis2 { down: slot, .. }, Part::Down)
        | (Self::Axis2 { left: slot, .. }, Part::Left)
        | (Self::Axis2 { right: slot, .. }, Part::Right)
        | (Self::Pair { x: slot, .. }, Part::X)
        | (Self::Pair { y: slot, .. }, Part::Y)) = (self, part)
        else {
            return false;
        };
        *slot = control;
        true
    }

    /// Every control this source reads, with the part it sits in.
    pub(crate) fn controls(&self) -> impl Iterator<Item = (Part, Control)> + '_ {
        self.parts()
            .iter()
            .filter_map(|part| self.get(*part).map(|control| (*part, control)))
    }

    /// Whether two sources have the same shape, whatever their controls.
    pub(crate) const fn same_shape(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Control(_), Self::Control(_))
                | (Self::Axis1 { .. }, Self::Axis1 { .. })
                | (Self::Axis2 { .. }, Self::Axis2 { .. })
                | (Self::Pair { .. }, Self::Pair { .. })
        )
    }

    /// Read the text form [`Display`](fmt::Display) writes.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let inside = |name: &str| -> Option<Vec<Control>> {
            text.strip_prefix(name)?
                .strip_prefix('(')?
                .strip_suffix(')')?
                .split(',')
                .map(|item| Control::parse(item.trim()))
                .collect()
        };
        if let Some(controls) = inside("axis1") {
            let [negative, positive] = controls.try_into().ok()?;
            return Some(Self::Axis1 { negative, positive });
        }
        if let Some(controls) = inside("axis2") {
            let [up, down, left, right] = controls.try_into().ok()?;
            return Some(Self::Axis2 {
                up,
                down,
                left,
                right,
            });
        }
        if let Some(controls) = inside("pair") {
            let [x, y] = controls.try_into().ok()?;
            return Some(Self::Pair { x, y });
        }
        Control::parse(text).map(Self::Control)
    }
}

/// The text form: a control (`key:Space`), or a shape around several —
/// `axis1(negative, positive)`, `axis2(up, down, left, right)`,
/// `pair(x, y)`.
impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Control(control) => write!(f, "{control}"),
            Self::Axis1 { negative, positive } => write!(f, "axis1({negative}, {positive})"),
            Self::Axis2 {
                up,
                down,
                left,
                right,
            } => write!(f, "axis2({up}, {down}, {left}, {right})"),
            Self::Pair { x, y } => write!(f, "pair({x}, {y})"),
        }
    }
}

/// One binding: a source, and everything that shapes what it produces.
///
/// Built with the constructors below and the chaining methods after them:
///
/// ```
/// use renew_event::KeyCode;
/// use renew_input::{Bind, Control, Interaction, Processor, Stick, q16};
///
/// let save = Bind::key(KeyCode::KeyS).modifier(Control::Key(KeyCode::ControlLeft));
/// let charge = Bind::key(KeyCode::Space).interact(Interaction::Hold { ms: 400 });
/// let aim = Bind::stick(Stick::Right)
///     .with(Processor::RadialDeadZone { inner: q16::milli(150), outer: q16::milli(950) })
///     .with(Processor::Exponent(q16::milli(1500)));
/// # let _ = (save, charge, aim);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Bind {
    /// The controls read.
    pub source: Source,
    /// Controls that must all be down for the source to count: a chord.
    /// While a chord is being used, the same control bound without the
    /// modifiers does not also fire.
    pub modifiers: [Option<Control>; 2],
    /// Applied to the source's value, in order.
    pub processors: Vec<Processor>,
    /// What the control has to do for the action to fire.
    pub interaction: Interaction,
    /// How far the value must be from nought to count as down, Q16.16.
    /// Half by default, which is where a trigger feels pressed. Once
    /// down, the control counts as down until it falls below three
    /// quarters of this, so a value hovering at the point does not
    /// flicker.
    pub press_point: i32,
    /// Which binding groups this binding belongs to, one bit each. A
    /// player reads a binding only if they share a group with it; by
    /// default a binding is in every group and every player reads it.
    /// See [`Bind::group`].
    pub groups: u32,
}

impl Bind {
    /// A binding reading `source`, with nothing else set.
    #[must_use]
    pub const fn new(source: Source) -> Self {
        Self {
            source,
            modifiers: [None, None],
            processors: Vec::new(),
            interaction: Interaction::Press,
            press_point: HALF,
            groups: u32::MAX,
        }
    }

    /// One control.
    #[must_use]
    pub const fn control(control: Control) -> Self {
        Self::new(Source::Control(control))
    }

    /// A key.
    #[must_use]
    pub const fn key(code: KeyCode) -> Self {
        Self::control(Control::Key(code))
    }

    /// A mouse button.
    #[must_use]
    pub const fn mouse(button: PointerButton) -> Self {
        Self::control(Control::Mouse(button))
    }

    /// A controller button.
    #[must_use]
    pub const fn pad(button: GamepadButton) -> Self {
        Self::control(Control::Pad(button))
    }

    /// A controller axis: a trigger, or one axis of a stick.
    #[must_use]
    pub const fn axis(axis: GamepadAxis) -> Self {
        Self::control(Control::Axis(axis))
    }

    /// Two keys as one axis.
    #[must_use]
    pub const fn keys1(negative: KeyCode, positive: KeyCode) -> Self {
        Self::new(Source::Axis1 {
            negative: Control::Key(negative),
            positive: Control::Key(positive),
        })
    }

    /// Four keys as a two-dimensional vector.
    #[must_use]
    pub const fn keys2(up: KeyCode, down: KeyCode, left: KeyCode, right: KeyCode) -> Self {
        Self::new(Source::Axis2 {
            up: Control::Key(up),
            down: Control::Key(down),
            left: Control::Key(left),
            right: Control::Key(right),
        })
    }

    /// The directional pad as a two-dimensional vector.
    #[must_use]
    pub const fn dpad() -> Self {
        Self::new(Source::Axis2 {
            up: Control::Pad(GamepadButton::DpadUp),
            down: Control::Pad(GamepadButton::DpadDown),
            left: Control::Pad(GamepadButton::DpadLeft),
            right: Control::Pad(GamepadButton::DpadRight),
        })
    }

    /// A stick as a two-dimensional vector, +Y up, with
    /// [`STICK_DEAD_ZONE`] already applied. A dead zone added with
    /// [`with`](Self::with) replaces that one; to read the stick raw, use
    /// [`Bind::new`] with a [`Source::Pair`] of its axes.
    #[must_use]
    pub fn stick(stick: Stick) -> Self {
        let (x, y) = stick.axes();
        let mut bind = Self::new(Source::Pair {
            x: Control::Axis(x),
            y: Control::Axis(y),
        });
        bind.processors.push(STICK_DEAD_ZONE);
        bind
    }

    /// Raw pointer motion this tick as a vector, in device counts.
    /// **+Y is downward**, as the device reports it; add
    /// [`Processor::InvertY`] for a view that looks up when the mouse
    /// moves away, and [`Processor::Scale`] for a sensitivity.
    #[must_use]
    pub const fn mouse_motion() -> Self {
        Self::new(Source::Pair {
            x: Control::MotionX,
            y: Control::MotionY,
        })
    }

    /// Where the pointer is in the window as a vector, in physical
    /// pixels from the top-left corner, **+Y downward**. For aiming at a
    /// point on screen; for turning a view, bind
    /// [`mouse_motion`](Self::mouse_motion) instead.
    #[must_use]
    pub const fn pointer_position() -> Self {
        Self::new(Source::Pair {
            x: Control::PointerX,
            y: Control::PointerY,
        })
    }

    /// The wheel this tick as a vector.
    #[must_use]
    pub const fn wheel() -> Self {
        Self::new(Source::Pair {
            x: Control::WheelX,
            y: Control::WheelY,
        })
    }

    /// The vertical wheel this tick as one axis.
    #[must_use]
    pub const fn wheel_y() -> Self {
        Self::control(Control::WheelY)
    }

    /// Add a processor after the ones already there. A dead zone added to
    /// a binding that still starts with the default [`STICK_DEAD_ZONE`]
    /// takes its place instead.
    #[must_use]
    pub fn with(mut self, processor: Processor) -> Self {
        let dead_zone = matches!(
            processor,
            Processor::RadialDeadZone { .. } | Processor::AxialDeadZone { .. }
        );
        match self.processors.first_mut() {
            Some(first) if dead_zone && *first == STICK_DEAD_ZONE => *first = processor,
            _ => self.processors.push(processor),
        }
        self
    }

    /// Require `control` to be down as well: a chord. Up to two; a third
    /// replaces the second.
    #[must_use]
    pub fn modifier(mut self, control: Control) -> Self {
        if self.modifiers[0].is_none() {
            self.modifiers[0] = Some(control);
        } else {
            self.modifiers[1] = Some(control);
        }
        self
    }

    /// Set what the control has to do for the action to fire.
    #[must_use]
    pub fn interact(mut self, interaction: Interaction) -> Self {
        self.interaction = interaction;
        self
    }

    /// Set how far from nought counts as down, Q16.16.
    #[must_use]
    pub fn press_point(mut self, point: i32) -> Self {
        self.press_point = point;
        self
    }

    /// Put this binding in group `index` (0 to 31), and take it out of
    /// "every group" the first time this is called.
    ///
    /// Groups are how two players share one keyboard: bind one set of
    /// keys in group 0 and another in group 1, and give each player one
    /// of the groups with `Input::set_groups`. Bindings left in every
    /// group — a controller's, say — are read by both.
    #[must_use]
    pub fn group(mut self, index: u8) -> Self {
        let bit = 1u32 << (index % 32);
        if self.groups == u32::MAX {
            self.groups = bit;
        } else {
            self.groups |= bit;
        }
        self
    }

    /// How many modifiers this binding requires.
    pub(crate) fn modifier_count(&self) -> usize {
        self.modifiers.iter().flatten().count()
    }

    /// Whether this binding's modifiers are the same set as `other`'s.
    pub(crate) fn same_modifiers(&self, other: [Option<Control>; 2]) -> bool {
        let sorted = |mut pair: [Option<Control>; 2]| {
            pair.sort();
            pair
        };
        sorted(self.modifiers) == sorted(other)
    }
}

impl Digest for Part {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.tag(match self {
            Self::Main => 0,
            Self::Negative => 1,
            Self::Positive => 2,
            Self::Up => 3,
            Self::Down => 4,
            Self::Left => 5,
            Self::Right => 6,
            Self::X => 7,
            Self::Y => 8,
        });
    }
}

impl Digest for Source {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            Self::Control(control) => {
                hasher.tag(0);
                control.feed(hasher);
            }
            Self::Axis1 { negative, positive } => {
                hasher.tag(1);
                negative.feed(hasher);
                positive.feed(hasher);
            }
            Self::Axis2 {
                up,
                down,
                left,
                right,
            } => {
                hasher.tag(2);
                for control in [up, down, left, right] {
                    control.feed(hasher);
                }
            }
            Self::Pair { x, y } => {
                hasher.tag(3);
                x.feed(hasher);
                y.feed(hasher);
            }
        }
    }
}

impl Digest for Bind {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            source,
            modifiers,
            processors,
            interaction,
            press_point,
            groups,
        } = self;
        source.feed(hasher);
        modifiers.feed(hasher);
        processors.feed(hasher);
        interaction.feed(hasher);
        press_point.feed(hasher);
        groups.feed(hasher);
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::{assert_all_distinct, of};

    const A: Control = Control::Key(KeyCode::KeyA);
    const B: Control = Control::Key(KeyCode::KeyB);
    const C: Control = Control::Key(KeyCode::KeyC);
    const D: Control = Control::Key(KeyCode::KeyD);

    #[test]
    fn every_source_shape_reads_back_from_its_text() {
        for (source, text) in [
            (Source::Control(A), "key:KeyA"),
            (
                Source::Axis1 {
                    negative: A,
                    positive: B,
                },
                "axis1(key:KeyA, key:KeyB)",
            ),
            (
                Source::Axis2 {
                    up: A,
                    down: B,
                    left: C,
                    right: D,
                },
                "axis2(key:KeyA, key:KeyB, key:KeyC, key:KeyD)",
            ),
            (Source::Pair { x: A, y: B }, "pair(key:KeyA, key:KeyB)"),
        ] {
            assert_eq!(source.to_string(), text);
            assert_eq!(Source::parse(text), Some(source), "{text}");
        }
    }

    #[test]
    fn a_shape_with_the_wrong_number_of_controls_is_refused() {
        for text in [
            "axis1(key:KeyA)",
            "axis1(key:KeyA, key:KeyB, key:KeyC)",
            "pair(key:KeyA)",
            "pair(key:KeyA, key:KeyB, key:KeyC)",
            "axis2(key:KeyA, key:KeyB)",
            "axis1(key:KeyA, key:Nope)",
            "triple(key:KeyA, key:KeyB)",
            "axis1 key:KeyA, key:KeyB",
        ] {
            assert_eq!(Source::parse(text), None, "{text}");
        }
    }

    #[test]
    fn constructors_name_the_control_they_say() {
        assert_eq!(
            Bind::mouse(PointerButton::Middle).source,
            Source::Control(Control::Mouse(PointerButton::Middle))
        );
        assert_eq!(Bind::wheel_y().source, Source::Control(Control::WheelY));
        assert_eq!(
            Bind::wheel().source,
            Source::Pair {
                x: Control::WheelX,
                y: Control::WheelY
            }
        );
    }

    #[test]
    fn groups_add_up_after_the_first_narrows_them() {
        assert_eq!(Bind::key(KeyCode::KeyA).groups, u32::MAX);
        assert_eq!(Bind::key(KeyCode::KeyA).group(1).groups, 0b10);
        assert_eq!(Bind::key(KeyCode::KeyA).group(1).group(3).groups, 0b1010);
        // Past the last group the index wraps, as the documentation says.
        assert_eq!(Bind::key(KeyCode::KeyA).group(33).groups, 0b10);
    }

    #[test]
    fn every_part_source_and_binding_setting_has_its_own_digest() {
        assert_all_distinct(&[
            Part::Main,
            Part::Negative,
            Part::Positive,
            Part::Up,
            Part::Down,
            Part::Left,
            Part::Right,
            Part::X,
            Part::Y,
        ]);
        assert_all_distinct(&[
            Source::Control(A),
            Source::Axis1 {
                negative: A,
                positive: B,
            },
            Source::Axis1 {
                negative: B,
                positive: A,
            },
            Source::Axis2 {
                up: A,
                down: B,
                left: C,
                right: D,
            },
            Source::Axis2 {
                up: B,
                down: A,
                left: C,
                right: D,
            },
            Source::Pair { x: A, y: B },
        ]);
        let base = Bind::key(KeyCode::KeyA);
        assert_all_distinct(&[
            base.clone(),
            base.clone().group(2),
            base.clone().press_point(1),
            base.clone().modifier(B),
            base.clone().interact(Interaction::Toggle),
            base.with(Processor::Invert),
        ]);
        assert_eq!(of(&Bind::key(KeyCode::KeyA)), of(&Bind::key(KeyCode::KeyA)));
    }
}
