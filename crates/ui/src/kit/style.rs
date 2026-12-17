//! Styling: the resolved visual style of an element, the properties a
//! rule can set, selectors over classes and interaction states, style
//! sheets, state transitions with easing, and keyframed animations.
//!
//! **The cascade.** An element's own [`super::Layout`] and [`Look`] are
//! the base. Every sheet rule whose selector matches is applied over
//! it — less specific rules first, then in sheet order — and finally
//! the element's inline overrides ([`super::Interface::set_props`]).
//! Text colour, size, face and weight inherit from the parent when
//! nothing on the element sets them.

use renew_fixed::{Angle, Fixed};

use super::fx::{self, f};
use super::layout::{AlignItems, Justify, Layout};
use super::text::{FontId, TextAlign, TextStyle};
use super::types::{Border, Color, Corners, Fill, Length, Shadow, Transform2};
use crate::Edges;

/// A set of interaction states, one bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State(pub u16);

impl State {
    /// No state.
    pub const NONE: Self = Self(0);
    /// The pointer is over the element or one of its descendants.
    pub const HOVER: Self = Self(1);
    /// The element took a press that is still held.
    pub const PRESSED: Self = Self(1 << 1);
    /// The element holds keyboard and gamepad focus.
    pub const FOCUSED: Self = Self(1 << 2);
    /// The element, or an ancestor, is disabled.
    pub const DISABLED: Self = Self(1 << 3);
    /// A toggle or radio is on.
    pub const CHECKED: Self = Self(1 << 4);
    /// A tab, row or item is the chosen one.
    pub const SELECTED: Self = Self(1 << 5);
    /// A dropdown or tree row is open.
    pub const OPEN: Self = Self(1 << 6);
    /// The element is being dragged.
    pub const DRAGGING: Self = Self(1 << 7);
    /// A drag is over this drop target.
    pub const DROP_HOVER: Self = Self(1 << 8);
    /// The element holds focus and the focus ring shows: before any
    /// pointer press, after keys or a gamepad, or as the game set with
    /// `Interface::set_focus_visible` / `set_input_device`. A pointer
    /// click focuses without it.
    pub const FOCUS_RING: Self = Self(1 << 9);

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any bit of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Both sets together.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// This set without `other`.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// This set with `other` set or cleared.
    #[must_use]
    pub const fn set(self, other: Self, on: bool) -> Self {
        if on {
            self.with(other)
        } else {
            self.without(other)
        }
    }
}

impl core::ops::BitOr for State {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.with(other)
    }
}

/// How a value moves between two states over time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Easing {
    /// Constant speed.
    #[default]
    Linear,
    /// Accelerating from rest.
    InQuad,
    /// Decelerating to rest.
    OutQuad,
    /// Accelerating then decelerating.
    InOutQuad,
    /// Decelerating to rest, sharper.
    OutCubic,
    /// Accelerating then decelerating, sharper.
    InOutCubic,
    /// Overshooting the end slightly before settling.
    OutBack,
    /// Jumping in this many equal steps.
    Steps(u8),
    /// A cubic Bézier through `(0,0)`, `(x1,y1)`, `(x2,y2)`, `(1,1)`;
    /// `y` values may leave `[0, 1]` for overshoot.
    CubicBezier(Fixed, Fixed, Fixed, Fixed),
}

impl Easing {
    /// The eased progress for linear progress `t` in `[0, 1]`.
    #[must_use]
    pub fn apply(self, t: Fixed) -> Fixed {
        let t = t.clamp(Fixed::ZERO, Fixed::ONE);
        let one = Fixed::ONE;
        match self {
            Self::Linear => t,
            Self::InQuad => t * t,
            Self::OutQuad => one - (one - t) * (one - t),
            Self::InOutQuad => {
                if t < fx::ratio(1, 2) {
                    f(2) * t * t
                } else {
                    one - f(2) * (one - t) * (one - t)
                }
            }
            Self::OutCubic => {
                let u = one - t;
                one - u * u * u
            }
            Self::InOutCubic => {
                if t < fx::ratio(1, 2) {
                    f(4) * t * t * t
                } else {
                    let u = one - t;
                    one - f(4) * u * u * u
                }
            }
            Self::OutBack => {
                let overshoot = fx::ratio(170_158, 100_000);
                let u = t - one;
                one + (overshoot + one) * u * u * u + overshoot * u * u
            }
            Self::Steps(steps) => {
                let steps = f(i32::from(steps.max(1)));
                fx::floor(t * steps) / steps
            }
            Self::CubicBezier(x1, y1, x2, y2) => {
                let curve = |a: Fixed, b: Fixed, u: Fixed| {
                    let v = one - u;
                    f(3) * v * v * u * a + f(3) * v * u * u * b + u * u * u
                };
                // x is monotonic in the parameter for control points in
                // [0, 1], so bisection finds the parameter for `t`.
                let (mut low, mut high) = (Fixed::ZERO, one);
                for _ in 0..18 {
                    let mid = (low + high) / f(2);
                    if curve(x1, x2, mid) < t {
                        low = mid;
                    } else {
                        high = mid;
                    }
                }
                curve(y1, y2, (low + high) / f(2))
            }
        }
    }
}

/// How an element's animatable properties move when its resolved style
/// changes: colours, opacity, border, radius, shadow, transform and
/// pixel sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transition {
    /// Seconds the change takes; zero snaps.
    pub duration: Fixed,
    /// Seconds before it starts.
    pub delay: Fixed,
    /// The curve it follows.
    pub easing: Easing,
}

impl Transition {
    /// A transition of `milliseconds` with the given easing.
    #[must_use]
    pub const fn ms(milliseconds: i32, easing: Easing) -> Self {
        Self {
            duration: Fixed::from_ratio(milliseconds, 1000),
            delay: Fixed::ZERO,
            easing,
        }
    }
}

/// The resolved visual style of one element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// What fills the element's box.
    pub background: Fill,
    /// The outline drawn inside the box.
    pub border: Border,
    /// Corner radii.
    pub radius: Corners,
    /// The shadow behind the box.
    pub shadow: Shadow,
    /// Opacity of the element and everything under it, `[0, 1]`.
    pub opacity: Fixed,
    /// How its text is set.
    pub text: TextStyle,
    /// A draw-time transform; layout is unaffected.
    pub transform: Transform2,
    /// How changes to the above are animated.
    pub transition: Transition,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            background: Fill::None,
            border: Border::default(),
            radius: Corners::ZERO,
            shadow: Shadow::default(),
            opacity: Fixed::ONE,
            text: TextStyle::default(),
            transform: Transform2::IDENTITY,
            transition: Transition::default(),
        }
    }
}

impl Look {
    /// This look moved `t` of the way to `to`. Discrete fields (font,
    /// alignment, wrapping) take `to`'s value at once.
    #[must_use]
    pub fn lerp(&self, to: &Self, t: Fixed) -> Self {
        Self {
            background: self.background.lerp(to.background, t),
            border: Border {
                width: fx::lerp(self.border.width, to.border.width, t),
                color: self.border.color.lerp(to.border.color, t),
            },
            radius: self.radius.lerp(to.radius, t),
            shadow: self.shadow.lerp(to.shadow, t),
            opacity: fx::lerp(self.opacity, to.opacity, t),
            text: TextStyle {
                color: self.text.color.lerp(to.text.color, t),
                halo: self.text.halo.lerp(to.text.halo, t),
                ..to.text
            },
            transform: self.transform.lerp(to.transform, t),
            transition: to.transition,
        }
    }
}

/// Which inherited text properties an element sets for itself.
pub(crate) mod text_bits {
    pub const COLOR: u8 = 1;
    pub const SIZE: u8 = 2;
    pub const FONT: u8 = 4;
    pub const BOLD: u8 = 8;
}

/// One property a rule, an inline override or a keyframe can set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prop {
    /// The plate's fill.
    Background(Fill),
    /// The outline's colour.
    BorderColor(Color),
    /// The outline's width in logical pixels.
    BorderWidth(Fixed),
    /// One radius for every corner.
    Radius(Fixed),
    /// Per-corner radii.
    Corners(Corners),
    /// The shadow behind the plate.
    Shadow(Shadow),
    /// Opacity of the element and its subtree.
    Opacity(Fixed),
    /// Ink colour (inherited by children).
    TextColor(Color),
    /// Pixels per em (inherited by children).
    FontSize(Fixed),
    /// The face (inherited by children).
    Font(FontId),
    /// The bold face (inherited by children).
    Bold(bool),
    /// Horizontal text placement.
    TextAlign(TextAlign),
    /// Vertical text placement.
    TextVAlign(TextAlign),
    /// Whether text wraps at the box's width.
    Wrap(bool),
    /// Whether overflowing text ends in an ellipsis.
    Ellipsis(bool),
    /// The most lines of text shown; zero is no limit.
    MaxLines(u16),
    /// Whether text too large for its box shrinks to fit.
    FitText(bool),
    /// A halo colour behind the ink.
    Halo(Color),
    /// Draw-time translation in logical pixels.
    Translate(Fixed, Fixed),
    /// Draw-time uniform scale.
    Scale(Fixed),
    /// Draw-time rotation.
    Rotate(Angle),
    /// The point scale and rotation hold still, as box fractions.
    TransformOrigin(Fixed, Fixed),
    /// How changes are animated.
    Transition(Transition),
    /// Box width.
    Width(Length),
    /// Box height.
    Height(Length),
    /// Lower bound on the width.
    MinWidth(Length),
    /// Lower bound on the height.
    MinHeight(Length),
    /// Upper bound on the width.
    MaxWidth(Length),
    /// Upper bound on the height.
    MaxHeight(Length),
    /// Space inside the box.
    Padding(Edges),
    /// Space outside the box.
    Margin(Edges),
    /// Space between children on the main axis.
    Gap(Fixed),
    /// Share of the parent's leftover main-axis space.
    Grow(Fixed),
    /// Cross-axis placement of children.
    Align(AlignItems),
    /// Main-axis placement of children.
    Justify(Justify),
    /// Share of the parent's main-axis overflow given up; zero opts out
    /// of the default that lets wrapping text in a row give way.
    Shrink(Fixed),
    /// Main-axis size before growing or shrinking.
    Basis(Length),
    /// In the flow, or absolute.
    Position(super::layout::Position),
    /// Paint and hit order among siblings.
    ZIndex(i16),
    /// Whether content outside the box is cut.
    Overflow(super::layout::Overflow),
    /// Flex, grid, radial, or not laid out at all.
    Display(super::layout::Display),
}

impl Prop {
    /// Whether the property feeds layout rather than only the picture.
    #[must_use]
    pub const fn is_layout(&self) -> bool {
        matches!(
            self,
            Self::Width(_)
                | Self::Height(_)
                | Self::MinWidth(_)
                | Self::MinHeight(_)
                | Self::MaxWidth(_)
                | Self::MaxHeight(_)
                | Self::Padding(_)
                | Self::Margin(_)
                | Self::Gap(_)
                | Self::Grow(_)
                | Self::Align(_)
                | Self::Justify(_)
                | Self::Shrink(_)
                | Self::Basis(_)
                | Self::Position(_)
                | Self::ZIndex(_)
                | Self::Overflow(_)
                | Self::Display(_)
                | Self::FontSize(_)
                | Self::Font(_)
                | Self::Bold(_)
                | Self::Wrap(_)
                | Self::Ellipsis(_)
                | Self::MaxLines(_)
                | Self::FitText(_)
                | Self::TextAlign(_)
                | Self::TextVAlign(_)
        )
    }

    /// Write this property into a layout and look, recording which
    /// inherited text properties it set.
    pub(crate) fn apply(&self, layout: &mut Layout, look: &mut Look, mask: &mut u8) {
        match *self {
            Self::Background(fill) => look.background = fill,
            Self::BorderColor(color) => look.border.color = color,
            Self::BorderWidth(width) => look.border.width = width,
            Self::Radius(radius) => look.radius = Corners::all(radius),
            Self::Corners(corners) => look.radius = corners,
            Self::Shadow(shadow) => look.shadow = shadow,
            Self::Opacity(opacity) => look.opacity = opacity,
            Self::TextColor(color) => {
                look.text.color = color;
                *mask |= text_bits::COLOR;
            }
            Self::FontSize(size) => {
                look.text.size = size;
                *mask |= text_bits::SIZE;
            }
            Self::Font(font) => {
                look.text.font = font;
                *mask |= text_bits::FONT;
            }
            Self::Bold(bold) => {
                look.text.bold = bold;
                *mask |= text_bits::BOLD;
            }
            Self::TextAlign(align) => look.text.align = align,
            Self::TextVAlign(align) => look.text.valign = align,
            Self::Wrap(wrap) => look.text.wrap = wrap,
            Self::Ellipsis(ellipsis) => look.text.ellipsis = ellipsis,
            Self::MaxLines(lines) => look.text.max_lines = lines,
            Self::FitText(fit) => look.text.fit = fit,
            Self::Halo(color) => look.text.halo = color,
            Self::Translate(x, y) => look.transform.translate = (x, y),
            Self::Scale(scale) => look.transform.scale = (scale, scale),
            Self::Rotate(angle) => look.transform.rotate = angle,
            Self::TransformOrigin(x, y) => look.transform.origin = (x, y),
            Self::Transition(transition) => look.transition = transition,
            Self::Width(length) => layout.width = length,
            Self::Height(length) => layout.height = length,
            Self::MinWidth(length) => layout.min_width = length,
            Self::MinHeight(length) => layout.min_height = length,
            Self::MaxWidth(length) => layout.max_width = length,
            Self::MaxHeight(length) => layout.max_height = length,
            Self::Padding(edges) => layout.padding = edges,
            Self::Margin(edges) => layout.margin = edges,
            Self::Gap(gap) => layout.gap = gap,
            Self::Grow(grow) => layout.grow = grow,
            Self::Align(align) => layout.align = align,
            Self::Justify(justify) => layout.justify = justify,
            Self::Shrink(shrink) => layout.shrink = Some(shrink),
            Self::Basis(basis) => layout.basis = basis,
            Self::Position(position) => layout.position = position,
            Self::ZIndex(z_index) => layout.z_index = z_index,
            Self::Overflow(overflow) => layout.overflow = overflow,
            Self::Display(display) => layout.display = display,
        }
    }
}

/// Which elements a rule applies to: a class (or every element), in a
/// given combination of states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    /// The class the element must carry; `None` matches every element.
    pub class: Option<String>,
    /// States that must all be set.
    pub on: State,
    /// States that must all be clear.
    pub off: State,
}

impl Selector {
    /// Elements carrying `class`, in any state.
    #[must_use]
    pub fn class(class: &str) -> Self {
        Self {
            class: Some(class.to_owned()),
            on: State::NONE,
            off: State::NONE,
        }
    }

    /// Every element.
    #[must_use]
    pub const fn any() -> Self {
        Self {
            class: None,
            on: State::NONE,
            off: State::NONE,
        }
    }

    /// Additionally require `state` to be set.
    #[must_use]
    pub fn state(mut self, state: State) -> Self {
        self.on = self.on.with(state);
        self
    }

    /// Additionally require `state` to be clear.
    #[must_use]
    pub fn not(mut self, state: State) -> Self {
        self.off = self.off.with(state);
        self
    }

    /// How specific the selector is: a class outranks none, and each
    /// named state outranks fewer. Later rules win ties.
    #[must_use]
    pub fn specificity(&self) -> u16 {
        let states = (self.on.0.count_ones() + self.off.0.count_ones()) as u16;
        u16::from(self.class.is_some()) + states * 2
    }
}

/// One rule: a selector and the properties it sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Which elements.
    pub selector: Selector,
    /// What they get.
    pub props: Vec<Prop>,
}

/// An ordered list of rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyleSheet {
    /// The rules, in authoring order.
    pub rules: Vec<Rule>,
}

impl StyleSheet {
    /// An empty sheet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a rule.
    pub fn rule(&mut self, selector: Selector, props: &[Prop]) -> &mut Self {
        self.rules.push(Rule {
            selector,
            props: props.to_vec(),
        });
        self
    }

    /// Append every rule of `other`, after this sheet's own.
    pub fn extend(&mut self, other: &Self) -> &mut Self {
        self.rules.extend(other.rules.iter().cloned());
        self
    }
}

/// One moment of a keyframed animation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyframe {
    /// When, as a fraction of the animation's duration.
    pub at: Fixed,
    /// What the element looks like then. Properties a frame does not
    /// name keep the value of the nearest earlier frame that does.
    pub props: Vec<Prop>,
}

/// A keyframed animation over an element's properties.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Animation {
    /// The frames, sorted by `at`.
    pub keyframes: Vec<Keyframe>,
    /// Seconds one pass takes.
    pub duration: Fixed,
    /// Seconds before the first pass.
    pub delay: Fixed,
    /// The curve between consecutive frames.
    pub easing: Easing,
    /// How many passes; zero repeats forever.
    pub iterations: u32,
    /// Whether odd passes run backwards.
    pub alternate: bool,
    /// Whether the last frame stays once the animation ends.
    pub hold: bool,
}

impl Animation {
    /// A single pass through `keyframes` over `duration` seconds.
    #[must_use]
    pub fn new(duration: Fixed, keyframes: Vec<Keyframe>) -> Self {
        Self {
            keyframes,
            duration,
            delay: Fixed::ZERO,
            easing: Easing::Linear,
            iterations: 1,
            alternate: false,
            hold: false,
        }
    }

    /// The same animation, repeating forever.
    #[must_use]
    pub fn looping(mut self) -> Self {
        self.iterations = 0;
        self
    }

    /// The same animation with odd passes reversed.
    #[must_use]
    pub fn alternating(mut self) -> Self {
        self.alternate = true;
        self
    }

    /// The same animation with a curve between frames.
    #[must_use]
    pub fn eased(mut self, easing: Easing) -> Self {
        self.easing = easing;
        self
    }

    /// The same animation, holding its last frame when it ends.
    #[must_use]
    pub fn holding(mut self) -> Self {
        self.hold = true;
        self
    }

    /// A two-frame animation from `from` to `to`.
    #[must_use]
    pub fn between(duration: Fixed, from: &[Prop], to: &[Prop]) -> Self {
        Self::new(
            duration,
            vec![
                Keyframe {
                    at: Fixed::ZERO,
                    props: from.to_vec(),
                },
                Keyframe {
                    at: Fixed::ONE,
                    props: to.to_vec(),
                },
            ],
        )
    }
}

/// A registered animation's handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnimationId(pub(crate) u32);

/// A playing animation on one element.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Playing {
    /// Which animation.
    pub animation: AnimationId,
    /// Seconds since it was started.
    pub elapsed: Fixed,
}

/// A running state transition on one element.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Transitioning {
    /// The look shown when the look's target last changed.
    pub from: Look,
    /// Seconds since then.
    pub elapsed: Fixed,
    /// The width and height runs, each on its own clock: a size on its
    /// way keeps going when only something else is restyled.
    pub size: (Option<SizeRun>, Option<SizeRun>),
}

/// One pixel size moving to its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SizeRun {
    /// The size shown when the target changed.
    pub from: Fixed,
    /// Seconds since the target changed.
    pub elapsed: Fixed,
    /// The timing it started with.
    pub spec: Transition,
}

/// Class names the built-in widgets carry and themes style.
pub mod class {
    /// The user root: page ground and inherited text style.
    pub const ROOT: &str = "root";
    /// A raised surface.
    pub const PANEL: &str = "panel";
    /// A recessed surface inside a panel.
    pub const WELL: &str = "well";
    /// Plain text.
    pub const LABEL: &str = "label";
    /// Secondary text.
    pub const MUTED: &str = "muted";
    /// A heading.
    pub const TITLE: &str = "title";
    /// A push button.
    pub const BUTTON: &str = "button";
    /// The emphasised button variant.
    pub const PRIMARY: &str = "primary";
    /// A switch or checkbox row.
    pub const TOGGLE: &str = "toggle";
    /// Also on a switch or checkbox built without a caption: the theme
    /// drops its padding so the mark ends flush with other controls.
    pub const TOGGLE_BARE: &str = "toggle-bare";
    /// The switch's track.
    pub const TOGGLE_TRACK: &str = "toggle-track";
    /// The switch's knob.
    pub const TOGGLE_KNOB: &str = "toggle-knob";
    /// A checkbox's box.
    pub const CHECK_BOX: &str = "check-box";
    /// A checkbox's mark.
    pub const CHECK_MARK: &str = "check-mark";
    /// A radio row.
    pub const RADIO: &str = "radio";
    /// The radio's ring.
    pub const RADIO_RING: &str = "radio-ring";
    /// The radio's dot.
    pub const RADIO_DOT: &str = "radio-dot";
    /// One segment of a segmented control.
    pub const SEGMENT: &str = "segment";
    /// A slider.
    pub const SLIDER: &str = "slider";
    /// The slider's groove.
    pub const SLIDER_TRACK: &str = "slider-track";
    /// The filled part of the groove.
    pub const SLIDER_FILL: &str = "slider-fill";
    /// The slider's handle.
    pub const SLIDER_THUMB: &str = "slider-thumb";
    /// A progress bar's groove.
    pub const PROGRESS: &str = "progress";
    /// A progress bar's filled part.
    pub const PROGRESS_FILL: &str = "progress-fill";
    /// A scrolling viewport.
    pub const SCROLL: &str = "scroll";
    /// One recycled row or cell of a virtual list.
    pub const LIST_ITEM: &str = "list-item";
    /// A tab container.
    pub const TABS: &str = "tabs";
    /// The row of tab headers.
    pub const TAB_BAR: &str = "tab-bar";
    /// One tab header.
    pub const TAB: &str = "tab";
    /// The selected-tab marker inside a header.
    pub const TAB_INDICATOR: &str = "tab-indicator";
    /// A tab's page.
    pub const TAB_PAGE: &str = "tab-page";
    /// A dropdown's closed face.
    pub const DROPDOWN: &str = "dropdown";
    /// The dropdown's arrow.
    pub const DROPDOWN_ARROW: &str = "dropdown-arrow";
    /// The dropdown's open list.
    pub const DROPDOWN_POPUP: &str = "dropdown-popup";
    /// One option in the open list.
    pub const DROPDOWN_ITEM: &str = "dropdown-item";
    /// A text field.
    pub const TEXT_INPUT: &str = "text-input";
    /// A tooltip plate.
    pub const TOOLTIP: &str = "tooltip";
    /// The dimming layer behind a modal.
    pub const MODAL_BACKDROP: &str = "modal-backdrop";
    /// A modal dialog's plate.
    pub const MODAL: &str = "modal";
    /// A toast plate.
    pub const TOAST: &str = "toast";
    /// A movable window.
    pub const WINDOW: &str = "window";
    /// A window's title bar.
    pub const WINDOW_TITLE: &str = "window-title";
    /// A window's close button.
    pub const WINDOW_CLOSE: &str = "window-close";
    /// A window's content area.
    pub const WINDOW_BODY: &str = "window-body";
    /// A tree row.
    pub const TREE_ITEM: &str = "tree-item";
    /// A tree row's expander arrow.
    pub const TREE_ARROW: &str = "tree-arrow";
    /// A row of input prompts.
    pub const PROMPT_ROW: &str = "prompt-row";
    /// One key cap or button glyph.
    pub const PROMPT_GLYPH: &str = "prompt-glyph";
    /// The verb beside a glyph.
    pub const PROMPT_LABEL: &str = "prompt-label";
    /// One pip of a discrete meter.
    pub const PIP: &str = "pip";
    /// A small count badge.
    pub const BADGE: &str = "badge";
    /// A thin dividing line.
    pub const SEPARATOR: &str = "separator";
}

/// The named values a theme is built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tokens {
    /// The ground behind everything.
    pub background: Color,
    /// Panels, windows, dialogs.
    pub surface: Color,
    /// Controls resting on a surface.
    pub raised: Color,
    /// A control under the pointer.
    pub raised_hover: Color,
    /// A control held down.
    pub raised_pressed: Color,
    /// Grooves, wells, input fields.
    pub sunken: Color,
    /// The accent: what is on, chosen or yours.
    pub primary: Color,
    /// The accent under the pointer.
    pub primary_hover: Color,
    /// The accent held down.
    pub primary_pressed: Color,
    /// Ink on the accent.
    pub on_primary: Color,
    /// Ink.
    pub text: Color,
    /// Secondary ink.
    pub text_muted: Color,
    /// Outlines and dividers.
    pub border: Color,
    /// The focus ring.
    pub focus: Color,
    /// Destructive or alarming.
    pub danger: Color,
    /// Positive.
    pub success: Color,
    /// Shadows under plates.
    pub shadow: Color,
    /// The dim behind a modal.
    pub scrim: Color,
    /// Corner radius of controls, logical pixels.
    pub radius: Fixed,
    /// The spacing unit, logical pixels.
    pub spacing: Fixed,
    /// Body text size, pixels per em.
    pub font_size: Fixed,
    /// Height of a one-line control.
    pub control_height: Fixed,
    /// Outline width.
    pub border_width: Fixed,
    /// Focus ring width.
    pub focus_width: Fixed,
    /// How state changes animate.
    pub transition: Transition,
}

/// The ink that reads better on `ground`: white or near-black.
#[must_use]
pub fn ink_on(ground: Color) -> Color {
    let dark = Color::hex(0x0b_0f17);
    if Color::WHITE.contrast(ground) >= dark.contrast(ground) {
        Color::WHITE
    } else {
        dark
    }
}

/// A theme: tokens, and the sheet they imply for every built-in class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// The values the sheet is built from.
    pub tokens: Tokens,
}

impl Theme {
    /// A dark theme with a blue accent.
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            tokens: Tokens {
                background: Color::hex(0x0f_1218),
                surface: Color::hex(0x1a_1f29),
                raised: Color::hex(0x27_2e3b),
                raised_hover: Color::hex(0x33_3c4d),
                raised_pressed: Color::hex(0x1f_2530),
                sunken: Color::hex(0x11_151c),
                primary: Color::hex(0x4c_8dff),
                primary_hover: Color::hex(0x6a_a1ff),
                primary_pressed: Color::hex(0x45_80e8),
                on_primary: Color::hex(0x06_1022),
                text: Color::hex(0xe8_ecf3),
                text_muted: Color::hex(0xa3_adbf),
                border: Color::hex(0x3a_4354),
                focus: Color::hex(0xff_c857),
                danger: Color::hex(0xe5_5b5b),
                success: Color::hex(0x5c_d08a),
                shadow: Color::rgba(0, 0, 0, 150),
                scrim: Color::rgba(4, 6, 10, 170),
                radius: f(8),
                spacing: f(8),
                font_size: f(18),
                control_height: f(40),
                border_width: f(1),
                focus_width: f(2),
                transition: Transition::ms(120, Easing::OutQuad),
            },
        }
    }

    /// A light theme with the same accent.
    #[must_use]
    pub const fn light() -> Self {
        Self {
            tokens: Tokens {
                background: Color::hex(0xee_f1f5),
                surface: Color::hex(0xff_ffff),
                raised: Color::hex(0xe9_edf3),
                raised_hover: Color::hex(0xdc_e3ec),
                raised_pressed: Color::hex(0xcd_d6e2),
                sunken: Color::hex(0xf3_f5f8),
                primary: Color::hex(0x1f_66e5),
                primary_hover: Color::hex(0x2a_6ae0),
                primary_pressed: Color::hex(0x15_52c0),
                on_primary: Color::hex(0xff_ffff),
                text: Color::hex(0x16_1b24),
                text_muted: Color::hex(0x4f_596b),
                border: Color::hex(0xc3_ccd9),
                focus: Color::hex(0xd9_7a00),
                danger: Color::hex(0xc9_3636),
                success: Color::hex(0x1f_8f4e),
                shadow: Color::rgba(20, 30, 50, 70),
                scrim: Color::rgba(20, 26, 38, 130),
                ..Self::dark().tokens
            },
        }
    }

    /// A high-contrast theme: pure black ground, white ink, thick
    /// outlines, a yellow focus ring, no animation. Every ink and
    /// ground pair is at least 7 to 1.
    #[must_use]
    pub const fn high_contrast() -> Self {
        Self {
            tokens: Tokens {
                background: Color::BLACK,
                surface: Color::BLACK,
                raised: Color::BLACK,
                raised_hover: Color::hex(0x00_3a66),
                raised_pressed: Color::hex(0x00_2744),
                sunken: Color::BLACK,
                primary: Color::hex(0x5c_e1ff),
                primary_hover: Color::hex(0x9c_edff),
                primary_pressed: Color::hex(0x2f_c4e8),
                on_primary: Color::BLACK,
                text: Color::WHITE,
                text_muted: Color::hex(0xe0_e0e0),
                border: Color::WHITE,
                focus: Color::hex(0xff_f000),
                danger: Color::hex(0xff_8a8a),
                success: Color::hex(0x7d_ff9c),
                shadow: Color::TRANSPARENT,
                scrim: Color::rgba(0, 0, 0, 235),
                radius: f(4),
                spacing: f(8),
                font_size: f(20),
                control_height: f(44),
                border_width: f(2),
                focus_width: f(4),
                transition: Transition {
                    duration: Fixed::ZERO,
                    delay: Fixed::ZERO,
                    easing: Easing::Linear,
                },
            },
        }
    }

    /// The style sheet these tokens imply for every built-in class.
    #[must_use]
    pub fn sheet(&self) -> StyleSheet {
        let t = &self.tokens;
        let s = t.spacing;
        let half = s / f(2);
        let mut sheet = StyleSheet::new();
        let cls = Selector::class;
        let move_ = Prop::Transition(t.transition);
        let focus_ring = [
            Prop::BorderColor(t.focus),
            Prop::BorderWidth(t.focus_width),
            Prop::Shadow(Shadow::glow(8, t.focus.with_alpha(110))),
        ];
        let disabled = [Prop::Opacity(fx::ratio(1, 2))];
        // Ink for the two saturated grounds: whichever of white and
        // near-black reads better on each.
        let on_danger = ink_on(t.danger);
        let plate_shadow = Shadow::drop(6, 18, t.shadow);

        sheet
            .rule(
                cls(class::ROOT),
                &[Prop::TextColor(t.text), Prop::FontSize(t.font_size)],
            )
            .rule(
                cls(class::PANEL),
                &[
                    Prop::Background(Fill::Solid(t.surface)),
                    Prop::Radius(t.radius * f(3) / f(2)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Shadow(plate_shadow),
                ],
            )
            .rule(
                cls(class::WELL),
                &[
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::Radius(t.radius),
                ],
            )
            .rule(cls(class::MUTED), &[Prop::TextColor(t.text_muted)])
            .rule(
                cls(class::TITLE),
                &[Prop::FontSize(t.font_size * f(3) / f(2)), Prop::Bold(true)],
            )
            .rule(
                cls(class::SEPARATOR),
                &[
                    Prop::Background(Fill::Solid(t.border)),
                    Prop::Height(Length::Px(t.border_width)),
                ],
            );

        // Buttons, and everything that behaves like one.
        for name in [class::BUTTON, class::DROPDOWN, class::SEGMENT] {
            sheet
                .rule(
                    cls(name),
                    &[
                        Prop::Background(Fill::Solid(t.raised)),
                        Prop::Radius(t.radius),
                        Prop::BorderColor(t.border),
                        Prop::BorderWidth(t.border_width),
                        Prop::Padding(Edges::symmetric(s * f(2), half)),
                        Prop::MinHeight(Length::Px(t.control_height)),
                        Prop::Align(AlignItems::Center),
                        Prop::Justify(Justify::Center),
                        Prop::Gap(s),
                        move_,
                    ],
                )
                .rule(
                    cls(name).state(State::HOVER),
                    &[Prop::Background(Fill::Solid(t.raised_hover))],
                )
                .rule(cls(name).state(State::FOCUS_RING), &focus_ring)
                .rule(
                    cls(name).state(State::PRESSED),
                    &[
                        Prop::Background(Fill::Solid(t.raised_pressed)),
                        Prop::Scale(fx::ratio(97, 100)),
                    ],
                )
                .rule(cls(name).state(State::DISABLED), &disabled);
        }
        sheet
            .rule(
                cls(class::PRIMARY),
                &[
                    Prop::Background(Fill::vertical(t.primary_hover, t.primary)),
                    Prop::TextColor(t.on_primary),
                    Prop::BorderColor(t.primary_pressed),
                    Prop::Bold(true),
                ],
            )
            .rule(
                cls(class::PRIMARY).state(State::HOVER),
                &[Prop::Background(Fill::Solid(t.primary_hover))],
            )
            .rule(
                cls(class::PRIMARY).state(State::PRESSED),
                &[Prop::Background(Fill::Solid(t.primary_pressed))],
            )
            .rule(
                // Faded accent on accent has no contrast left: a disabled
                // primary button falls back to the plain button's colours.
                cls(class::PRIMARY).state(State::DISABLED),
                &[
                    Prop::Background(Fill::Solid(t.raised)),
                    Prop::TextColor(t.text_muted),
                    Prop::BorderColor(t.border),
                ],
            )
            .rule(
                cls(class::DROPDOWN),
                &[Prop::Justify(Justify::SpaceBetween)],
            )
            .rule(cls(class::DROPDOWN_ARROW), &[Prop::TextColor(t.text_muted)])
            .rule(
                cls(class::SEGMENT).state(State::CHECKED),
                &[
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::TextColor(t.on_primary),
                    Prop::BorderColor(t.primary_pressed),
                    Prop::Bold(true),
                ],
            );

        // Toggles, checkboxes, radios.
        for name in [class::TOGGLE, class::RADIO] {
            sheet
                .rule(
                    cls(name),
                    &[
                        Prop::Gap(s + half),
                        Prop::Align(AlignItems::Center),
                        Prop::MinHeight(Length::Px(t.control_height)),
                        Prop::Radius(t.radius),
                        Prop::Padding(Edges::symmetric(half, Fixed::ZERO)),
                        move_,
                    ],
                )
                .rule(
                    cls(name).state(State::FOCUS_RING),
                    &[Prop::BorderColor(t.focus), Prop::BorderWidth(t.focus_width)],
                )
                .rule(cls(name).state(State::DISABLED), &disabled);
        }
        // A caption-less switch is its mark alone. A rule, not an inline
        // property, so the game's own toggle rules still reach it.
        sheet.rule(cls(class::TOGGLE_BARE), &[Prop::Padding(Edges::ZERO)]);
        sheet
            .rule(
                cls(class::TOGGLE_TRACK),
                &[
                    Prop::Width(Length::Px(f(46))),
                    Prop::Height(Length::Px(f(26))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    move_,
                ],
            )
            .rule(
                cls(class::TOGGLE_TRACK).state(State::HOVER),
                &[Prop::BorderColor(t.text_muted)],
            )
            .rule(
                cls(class::TOGGLE_TRACK).state(State::CHECKED),
                &[
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::BorderColor(t.primary),
                ],
            )
            .rule(
                cls(class::TOGGLE_KNOB),
                &[
                    Prop::Width(Length::Px(f(18))),
                    Prop::Height(Length::Px(f(18))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.text_muted)),
                    Prop::Translate(f(4), Fixed::ZERO),
                    move_,
                ],
            )
            .rule(
                cls(class::TOGGLE_KNOB).state(State::CHECKED),
                &[
                    Prop::Background(Fill::Solid(t.on_primary)),
                    Prop::Translate(f(24), Fixed::ZERO),
                ],
            )
            .rule(
                cls(class::CHECK_BOX),
                &[
                    Prop::Width(Length::Px(f(24))),
                    Prop::Height(Length::Px(f(24))),
                    Prop::Radius(t.radius / f(2)),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width.max(f(1))),
                    Prop::Align(AlignItems::Center),
                    Prop::Justify(Justify::Center),
                    move_,
                ],
            )
            .rule(
                cls(class::CHECK_BOX).state(State::CHECKED),
                &[
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::BorderColor(t.primary),
                ],
            )
            .rule(
                cls(class::CHECK_MARK),
                &[
                    Prop::Width(Length::Px(f(12))),
                    Prop::Height(Length::Px(f(12))),
                    Prop::Radius(f(2)),
                    Prop::Background(Fill::Solid(t.on_primary)),
                    Prop::Opacity(Fixed::ZERO),
                    Prop::Scale(fx::ratio(1, 2)),
                    move_,
                ],
            )
            .rule(
                cls(class::CHECK_MARK).state(State::CHECKED),
                &[Prop::Opacity(Fixed::ONE), Prop::Scale(Fixed::ONE)],
            )
            .rule(
                cls(class::RADIO_RING),
                &[
                    Prop::Width(Length::Px(f(24))),
                    Prop::Height(Length::Px(f(24))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width.max(f(1))),
                    Prop::Align(AlignItems::Center),
                    Prop::Justify(Justify::Center),
                    move_,
                ],
            )
            .rule(
                cls(class::RADIO_RING).state(State::CHECKED),
                &[Prop::BorderColor(t.primary), Prop::BorderWidth(f(2))],
            )
            .rule(
                cls(class::RADIO_DOT),
                &[
                    Prop::Width(Length::Px(f(12))),
                    Prop::Height(Length::Px(f(12))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::Opacity(Fixed::ZERO),
                    Prop::Scale(fx::ratio(1, 4)),
                    move_,
                ],
            )
            .rule(
                cls(class::RADIO_DOT).state(State::CHECKED),
                &[Prop::Opacity(Fixed::ONE), Prop::Scale(Fixed::ONE)],
            );

        // Sliders and bars.
        sheet
            .rule(
                cls(class::SLIDER),
                &[
                    Prop::MinHeight(Length::Px(t.control_height * f(3) / f(4))),
                    Prop::MinWidth(Length::Px(f(80))),
                    Prop::Radius(t.radius),
                    move_,
                ],
            )
            .rule(cls(class::SLIDER).state(State::DISABLED), &disabled)
            .rule(
                cls(class::SLIDER_TRACK),
                &[
                    Prop::Height(Length::Px(f(6))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                ],
            )
            .rule(
                cls(class::SLIDER_FILL),
                &[
                    Prop::Height(Length::Px(f(6))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.primary)),
                ],
            )
            .rule(
                cls(class::SLIDER_THUMB),
                &[
                    Prop::Width(Length::Px(f(20))),
                    Prop::Height(Length::Px(f(20))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.text)),
                    Prop::BorderColor(t.primary),
                    Prop::BorderWidth(f(2)),
                    Prop::Shadow(Shadow::drop(2, 6, t.shadow)),
                    move_,
                ],
            )
            .rule(
                cls(class::SLIDER_THUMB).state(State::HOVER),
                &[Prop::Scale(fx::ratio(115, 100))],
            )
            .rule(
                cls(class::SLIDER_THUMB).state(State::FOCUS_RING),
                &[
                    Prop::BorderColor(t.focus),
                    Prop::BorderWidth(t.focus_width.max(f(2))),
                    Prop::Shadow(Shadow::glow(10, t.focus.with_alpha(140))),
                ],
            )
            .rule(
                cls(class::SLIDER_THUMB).state(State::PRESSED),
                &[Prop::Scale(fx::ratio(125, 100))],
            )
            .rule(
                cls(class::PROGRESS),
                &[
                    Prop::Height(Length::Px(f(12))),
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                ],
            )
            .rule(
                cls(class::PROGRESS_FILL),
                &[
                    Prop::Corners(Corners::FULL),
                    Prop::Background(Fill::horizontal(t.primary_pressed, t.primary_hover)),
                ],
            )
            .rule(
                cls(class::PIP),
                &[
                    Prop::Width(Length::Px(f(14))),
                    Prop::Height(Length::Px(f(14))),
                    Prop::Radius(f(3)),
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    move_,
                ],
            )
            .rule(
                cls(class::PIP).state(State::CHECKED),
                &[
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::BorderColor(t.primary),
                ],
            )
            .rule(
                cls(class::BADGE),
                &[
                    Prop::Background(Fill::Solid(t.danger)),
                    Prop::TextColor(on_danger),
                    Prop::Corners(Corners::FULL),
                    Prop::Padding(Edges::symmetric(half + f(2), f(1))),
                    Prop::FontSize(t.font_size * f(3) / f(4)),
                    Prop::Bold(true),
                    Prop::MinWidth(Length::Px(f(20))),
                    Prop::Justify(Justify::Center),
                ],
            );

        // Lists, tabs, trees.
        for name in [class::LIST_ITEM, class::TREE_ITEM, class::DROPDOWN_ITEM] {
            sheet
                .rule(
                    cls(name),
                    &[
                        Prop::Padding(Edges::symmetric(s + half, half)),
                        Prop::Radius(t.radius * f(3) / f(4)),
                        Prop::Align(AlignItems::Center),
                        Prop::Gap(s),
                        Prop::MinHeight(Length::Px(t.control_height * f(4) / f(5))),
                        move_,
                    ],
                )
                .rule(
                    cls(name).state(State::HOVER),
                    &[Prop::Background(Fill::Solid(t.raised_hover))],
                )
                .rule(
                    cls(name).state(State::SELECTED),
                    &[
                        Prop::Background(Fill::Solid(t.primary)),
                        Prop::TextColor(t.on_primary),
                        Prop::Bold(true),
                    ],
                )
                .rule(
                    cls(name).state(State::FOCUS_RING),
                    &[Prop::BorderColor(t.focus), Prop::BorderWidth(t.focus_width)],
                )
                .rule(cls(name).state(State::DISABLED), &disabled);
        }
        sheet
            .rule(
                cls(class::TREE_ARROW),
                &[
                    Prop::TextColor(t.text_muted),
                    Prop::Width(Length::Px(f(16))),
                ],
            )
            .rule(
                cls(class::TAB_BAR),
                &[Prop::Gap(half), Prop::Align(AlignItems::End)],
            )
            .rule(
                cls(class::TAB),
                &[
                    Prop::Padding(Edges::symmetric(s * f(2), s)),
                    Prop::Corners(Corners::top(t.radius)),
                    Prop::TextColor(t.text_muted),
                    Prop::Justify(Justify::Center),
                    Prop::Align(AlignItems::Center),
                    Prop::MinHeight(Length::Px(t.control_height)),
                    move_,
                ],
            )
            .rule(
                cls(class::TAB).state(State::HOVER),
                &[
                    Prop::Background(Fill::Solid(t.raised)),
                    Prop::TextColor(t.text),
                ],
            )
            .rule(
                cls(class::TAB).state(State::SELECTED),
                &[
                    Prop::Background(Fill::Solid(t.raised)),
                    Prop::TextColor(t.text),
                    Prop::Bold(true),
                ],
            )
            .rule(
                cls(class::TAB).state(State::FOCUS_RING),
                &[Prop::BorderColor(t.focus), Prop::BorderWidth(t.focus_width)],
            )
            .rule(
                cls(class::TAB_INDICATOR),
                &[
                    Prop::Height(Length::Px(f(3))),
                    Prop::Background(Fill::Solid(t.primary)),
                    Prop::Opacity(Fixed::ZERO),
                    move_,
                ],
            )
            .rule(
                cls(class::TAB_INDICATOR).state(State::SELECTED),
                &[Prop::Opacity(Fixed::ONE)],
            )
            .rule(
                cls(class::TAB_PAGE),
                &[Prop::Padding(Edges::all(s * f(2))), Prop::Gap(s + half)],
            );

        // Fields, popups, overlays.
        sheet
            .rule(
                cls(class::TEXT_INPUT),
                &[
                    Prop::Background(Fill::Solid(t.sunken)),
                    Prop::Radius(t.radius),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Padding(Edges::symmetric(s + half, half)),
                    Prop::MinHeight(Length::Px(t.control_height)),
                    Prop::MinWidth(Length::Px(f(120))),
                    Prop::TextVAlign(TextAlign::Center),
                    move_,
                ],
            )
            .rule(
                cls(class::TEXT_INPUT).state(State::HOVER),
                &[Prop::BorderColor(t.text_muted)],
            )
            .rule(cls(class::TEXT_INPUT).state(State::FOCUSED), &focus_ring)
            .rule(cls(class::TEXT_INPUT).state(State::DISABLED), &disabled)
            .rule(
                cls(class::DROPDOWN_POPUP),
                &[
                    Prop::Background(Fill::Solid(t.raised)),
                    Prop::Radius(t.radius),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Padding(Edges::all(half)),
                    Prop::Shadow(plate_shadow),
                ],
            )
            .rule(
                cls(class::TOOLTIP),
                &[
                    Prop::Background(Fill::Solid(t.raised_hover)),
                    Prop::TextColor(t.text),
                    Prop::Radius(t.radius * f(3) / f(4)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Padding(Edges::symmetric(s + half, half + f(1))),
                    Prop::FontSize(t.font_size * f(7) / f(8)),
                    Prop::Shadow(Shadow::drop(3, 10, t.shadow)),
                    Prop::MaxWidth(Length::Px(f(360))),
                    Prop::Wrap(true),
                ],
            )
            .rule(
                cls(class::MODAL_BACKDROP),
                &[Prop::Background(Fill::Solid(t.scrim))],
            )
            .rule(
                cls(class::MODAL),
                &[
                    Prop::Background(Fill::Solid(t.surface)),
                    Prop::Radius(t.radius * f(2)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Padding(Edges::all(s * f(3))),
                    Prop::Gap(s * f(2)),
                    Prop::Shadow(Shadow::drop(12, 40, t.shadow)),
                ],
            )
            .rule(
                cls(class::TOAST),
                &[
                    Prop::Background(Fill::Solid(t.raised)),
                    Prop::Radius(t.radius),
                    Prop::BorderColor(t.primary),
                    Prop::BorderWidth(t.border_width.max(f(1))),
                    Prop::Padding(Edges::symmetric(s * f(2), s + half)),
                    Prop::Shadow(plate_shadow),
                    Prop::Gap(s),
                    Prop::Align(AlignItems::Center),
                ],
            )
            .rule(
                cls(class::WINDOW),
                &[
                    Prop::Background(Fill::Solid(t.surface)),
                    Prop::Radius(t.radius * f(3) / f(2)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width),
                    Prop::Shadow(Shadow::drop(10, 30, t.shadow)),
                ],
            )
            .rule(
                cls(class::WINDOW_TITLE),
                &[
                    Prop::Background(Fill::vertical(t.raised_hover, t.raised)),
                    Prop::Corners(Corners::top(t.radius * f(3) / f(2))),
                    Prop::Padding(Edges::symmetric(s * f(2), s)),
                    Prop::Align(AlignItems::Center),
                    Prop::Justify(Justify::SpaceBetween),
                    Prop::Bold(true),
                    Prop::MinHeight(Length::Px(t.control_height)),
                ],
            )
            .rule(
                cls(class::WINDOW_CLOSE),
                &[
                    Prop::Width(Length::Px(f(26))),
                    Prop::Height(Length::Px(f(26))),
                    Prop::Radius(t.radius / f(2)),
                    Prop::Align(AlignItems::Center),
                    Prop::Justify(Justify::Center),
                    Prop::TextColor(t.text_muted),
                    move_,
                ],
            )
            .rule(
                cls(class::WINDOW_CLOSE).state(State::HOVER),
                &[
                    Prop::Background(Fill::Solid(t.danger)),
                    Prop::TextColor(on_danger),
                ],
            )
            .rule(
                cls(class::WINDOW_BODY),
                &[Prop::Padding(Edges::all(s * f(2))), Prop::Gap(s)],
            )
            .rule(
                cls(class::PROMPT_ROW),
                &[Prop::Gap(s * f(2)), Prop::Align(AlignItems::Center)],
            )
            .rule(
                cls(class::PROMPT_GLYPH),
                &[
                    Prop::Background(Fill::vertical(t.raised_hover, t.raised)),
                    Prop::BorderColor(t.border),
                    Prop::BorderWidth(t.border_width.max(f(1))),
                    Prop::Radius(f(6)),
                    Prop::MinWidth(Length::Px(f(30))),
                    Prop::Height(Length::Px(f(30))),
                    Prop::Padding(Edges::symmetric(f(7), Fixed::ZERO)),
                    Prop::Align(AlignItems::Center),
                    Prop::Justify(Justify::Center),
                    Prop::Bold(true),
                    Prop::FontSize(t.font_size * f(7) / f(8)),
                    Prop::Shadow(Shadow::drop(2, 0, t.shadow)),
                ],
            )
            .rule(cls(class::PROMPT_LABEL), &[Prop::TextColor(t.text_muted)]);
        sheet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings_start_at_zero_and_end_at_one() {
        for easing in [
            Easing::Linear,
            Easing::InQuad,
            Easing::OutQuad,
            Easing::InOutQuad,
            Easing::OutCubic,
            Easing::InOutCubic,
            Easing::OutBack,
            Easing::CubicBezier(
                fx::ratio(1, 5),
                fx::ratio(4, 5),
                fx::ratio(1, 4),
                Fixed::ONE,
            ),
        ] {
            assert!(
                easing.apply(Fixed::ZERO).abs() < fx::ratio(1, 100),
                "{easing:?}"
            );
            assert!(
                (easing.apply(Fixed::ONE) - Fixed::ONE).abs() < fx::ratio(1, 100),
                "{easing:?}"
            );
        }
        assert_eq!(Easing::Steps(4).apply(fx::ratio(3, 8)), fx::ratio(1, 4));
        // A linear Bézier is the identity.
        let linear = Easing::CubicBezier(
            fx::ratio(1, 3),
            fx::ratio(1, 3),
            fx::ratio(2, 3),
            fx::ratio(2, 3),
        );
        assert!((linear.apply(fx::ratio(1, 2)) - fx::ratio(1, 2)).abs() < fx::ratio(1, 200));
    }

    #[test]
    fn the_high_contrast_theme_keeps_seven_to_one() {
        let t = Theme::high_contrast().tokens;
        for (ink, ground) in [
            (t.text, t.background),
            (t.text_muted, t.surface),
            (t.on_primary, t.primary),
            (t.focus, t.background),
            (t.text, t.raised_hover),
        ] {
            assert!(ink.contrast(ground) >= f(7), "{ink:?} on {ground:?}");
        }
    }
}
