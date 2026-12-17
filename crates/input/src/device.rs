//! What the physical devices are doing during one tick.

use core::ops::{BitAnd, BitOr, Not};

use renew_event::{GamepadAxis, GamepadButton, GamepadEvent, GamepadId, KeyCode, PointerButton};

use crate::control::{Control, ControlDevice, all_keys, bindable_key};
use crate::digest::{Digest, Fnv};
use crate::q16::{self, HALF, ONE};

/// How many controllers the layer tracks.
pub(crate) const PAD_COUNT: usize = 4;
/// Pointer motion below this many counts in a tick is a bump, not a hand
/// on the mouse, and does not make the mouse the device in use.
const MOTION_NOTICE: i64 = 8 * ONE as i64;
/// Pointer motion a listening rebind hears as a deliberate movement of
/// one mouse axis, in counts per tick.
const MOTION_HEARD: i64 = 48 * ONE as i64;
/// A suppressed axis is let back in once it has returned inside this.
const AXIS_REST: i32 = ONE / 4;
/// The most button changes held over for later ticks. Past this the
/// oldest changes are given up and every button simply takes the state
/// it was last reported in, so nothing can stay stuck.
const MAX_DEFERRED: usize = 64;
/// One notch of the wheel, in the units of `WindowEvent::Wheel`: the
/// window seam scales one line of a stepped wheel to 16. Smaller deltas
/// (a touchpad's pixels, a free-spinning wheel's fractions) add up to one.
pub(crate) const WHEEL_NOTCH: i64 = 16 * ONE as i64;
/// The most notches one wheel event turns into presses; past this they
/// could not all show before the held-over changes overflow anyway.
const MAX_NOTCHES: i64 = 16;
/// The wheel's two directions as buttons, one bit each.
const WHEEL_UP: u8 = 1;
const WHEEL_DOWN: u8 = 2;

/// The devices a player reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Devices {
    /// Nothing: the player exists and feels no input.
    None,
    /// The keyboard, the mouse and every controller — one player with the
    /// whole machine.
    All,
    /// The keyboard and the mouse.
    KeyboardMouse,
    /// One controller.
    Pad(GamepadId),
    /// The keyboard, the mouse and one controller.
    KeyboardMouseAndPad(GamepadId),
}

impl Devices {
    /// Whether the keyboard and mouse are among them.
    #[must_use]
    pub const fn keyboard_mouse(self) -> bool {
        matches!(
            self,
            Self::All | Self::KeyboardMouse | Self::KeyboardMouseAndPad(_)
        )
    }

    /// Whether controller `pad` is among them.
    #[must_use]
    pub const fn has_pad(self, pad: GamepadId) -> bool {
        match self {
            Self::All => true,
            Self::Pad(mine) | Self::KeyboardMouseAndPad(mine) => mine.0 == pad.0,
            Self::None | Self::KeyboardMouse => false,
        }
    }

    /// Whether the two sets share any device.
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        (self.keyboard_mouse() && other.keyboard_mouse())
            || (0..PAD_COUNT).any(|index| {
                let pad = GamepadId(u8::try_from(index).unwrap_or(u8::MAX));
                self.has_pad(pad) && other.has_pad(pad)
            })
    }
}

/// One device a player can be holding, for prompts and for rumble.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// The keyboard and mouse, which are used as one.
    KeyboardMouse,
    /// A controller.
    Pad(GamepadId),
}

/// A set of on/off controls, one bit each, as they move through a tick.
///
/// **At most one change of each control shows per tick.** A key tapped
/// twice between two ticks, or let go and pressed again, would otherwise
/// read as down on both ticks and the second press would be lost; instead
/// the changes that cannot show yet are held over and shown on the ticks
/// after, one per tick, in the order they happened.
#[derive(Debug, Clone, Copy, Default)]
struct Buttons<T> {
    /// Down now, as far as the ticks shown so far go.
    down: T,
    /// Went down during this tick.
    hit: T,
    /// Went up during this tick.
    up: T,
    /// Being ignored until released.
    stale: T,
    /// Reported as on (down or hit) on the tick before.
    shown: T,
    /// The state the device last reported, held-over changes included.
    physical: T,
}

trait Bits:
    Copy + Default + PartialEq + BitAnd<Output = Self> + BitOr<Output = Self> + Not<Output = Self>
{
}
impl<T> Bits for T where
    T: Copy + Default + PartialEq + BitAnd<Output = T> + BitOr<Output = T> + Not<Output = T>
{
}

impl<T: Bits> Buttons<T> {
    fn has(set: T, bit: T) -> bool {
        set & bit != T::default()
    }

    /// Apply one change now if it can show on this tick. `false` when it
    /// has to wait for a later one.
    fn apply(&mut self, bit: T, pressed: bool) -> bool {
        if pressed {
            if Self::has(self.down, bit) {
                return true;
            }
            // Already changed during this tick, or shown as on during the
            // last one although it is up: one tick must show it up first.
            if Self::has(self.hit | self.up | self.shown, bit) {
                return false;
            }
            self.down = self.down | bit;
            self.hit = self.hit | bit;
        } else if Self::has(self.down, bit) {
            self.down = self.down & !bit;
            self.up = self.up | bit;
        }
        true
    }

    /// The value bits for this tick.
    fn on(&self) -> T {
        (self.down | self.hit) & !self.stale
    }

    fn end_tick(&mut self) {
        self.shown = self.down | self.hit;
        self.hit = T::default();
        self.up = T::default();
        self.stale = self.stale & (self.down | self.physical);
    }

    fn release(&mut self) {
        *self = Self::default();
    }

    fn suppress(&mut self) {
        self.stale = self.down | self.hit | self.physical;
    }
}

/// A button change held over for a later tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Key(u128),
    Mouse(u32),
    Pad(u8, u32),
    Wheel(u8),
}

/// One controller's raw state.
#[derive(Debug, Clone, Copy, Default)]
struct PadRaw {
    buttons: Buttons<u32>,
    axes: [i32; 6],
    /// The axes as the pad last reported them, kept while the window has
    /// no focus (when `axes` reads as let go) so they can be restored
    /// when it comes back.
    reported: [i32; 6],
    /// Axis directions pushed past half way since the last tick: bit
    /// `2 * axis` for the positive direction, `2 * axis + 1` for negative.
    axis_hit: u16,
    /// Axes being ignored until they return to rest, one bit each.
    axis_stale: u8,
    /// Whether anything deliberate happened on it since the last tick.
    active: bool,
}

impl PadRaw {
    fn release(&mut self) {
        *self = Self::default();
    }

    /// Read as let go, but remember what the pad still reports.
    fn let_go(&mut self) {
        let physical = self.buttons.physical;
        let reported = self.reported;
        self.release();
        self.buttons.physical = physical;
        self.reported = reported;
    }

    /// Read what the pad reports again, as held rather than as pressed:
    /// nothing shows as a new press or a new push.
    fn take_back(&mut self) {
        self.buttons.down = self.buttons.physical;
        self.buttons.shown = self.buttons.physical;
        self.axes = self.reported;
    }
}

/// Every device's raw state.
#[derive(Debug, Clone, Default)]
pub(crate) struct Raw {
    keys: Buttons<u128>,
    mouse: Buttons<u32>,
    /// Movement and scrolling this tick, Q16.16 in 64 bits so a long tick
    /// cannot overflow what it adds up.
    motion: [i64; 2],
    wheel: [i64; 2],
    /// The wheel's directions as buttons: each notch is a press and a
    /// release, shown one per tick like any other button's changes.
    notches: Buttons<u8>,
    /// Vertical scrolling toward the next notch, Q16.16, signed by
    /// direction; a turn the other way starts it afresh.
    notch_part: i64,
    /// Where the pointer last was in the window, in pixels.
    pointer: [i32; 2],
    keyboard_mouse_active: bool,
    pads: [PadRaw; PAD_COUNT],
    /// Changes waiting for a tick of their own, oldest first.
    held_over: Vec<(Held, bool)>,
    /// The window does not have focus.
    unfocused: bool,
    /// Controllers are read while the window does not have focus.
    background_pads: bool,
    /// Controllers disconnected and not heard from since, one bit each.
    missing: u8,
}

// Keys are tracked as bits of a `u128`; the vocabulary must fit.
const _: () = assert!((KeyCode::Unidentified as u32) < u128::BITS);

const fn key_bit(code: KeyCode) -> u128 {
    1 << (code as u32)
}

/// A mouse button's bit, for the buttons there is room to track.
const fn mouse_bit(button: PointerButton) -> Option<u32> {
    let index = match button {
        PointerButton::Left => 0,
        PointerButton::Right => 1,
        PointerButton::Middle => 2,
        PointerButton::Back => 3,
        PointerButton::Forward => 4,
        PointerButton::Other(index) => {
            if index >= 27 {
                return None;
            }
            5 + index as u32
        }
    };
    Some(1 << index)
}

const fn on(flag: bool) -> i32 {
    if flag { ONE } else { 0 }
}

/// A 64-bit Q16.16 sum as a control value, saturating at the range of
/// one: ±32767 counts in a tick.
fn narrow(wide: i64) -> i32 {
    q16::saturate(wide)
}

impl Raw {
    /// Apply one button change, or hold it over if it cannot show yet.
    fn change(&mut self, held: Held, pressed: bool) {
        let waiting = self.held_over.iter().any(|(other, _)| *other == held);
        match held {
            Held::Key(bit) => set_physical(&mut self.keys.physical, bit, pressed),
            Held::Mouse(bit) => set_physical(&mut self.mouse.physical, bit, pressed),
            Held::Wheel(bit) => set_physical(&mut self.notches.physical, bit, pressed),
            Held::Pad(pad, bit) => {
                if let Some(pad) = self.pads.get_mut(usize::from(pad)) {
                    set_physical(&mut pad.buttons.physical, bit, pressed);
                }
            }
        }
        if waiting || !self.apply(held, pressed) {
            self.hold_over(held, pressed);
        }
    }

    /// Apply a change to the tick being gathered. `false` if it must wait.
    fn apply(&mut self, held: Held, pressed: bool) -> bool {
        let applied = match held {
            Held::Key(bit) => self.keys.apply(bit, pressed),
            Held::Mouse(bit) => self.mouse.apply(bit, pressed),
            Held::Wheel(bit) => self.notches.apply(bit, pressed),
            Held::Pad(pad, bit) => match self.pads.get_mut(usize::from(pad)) {
                Some(raw) => {
                    let fresh = pressed && !Buttons::has(raw.buttons.down, bit);
                    let applied = raw.buttons.apply(bit, pressed);
                    raw.active |= applied && fresh;
                    applied
                }
                None => true,
            },
        };
        if applied && pressed && matches!(held, Held::Key(_) | Held::Mouse(_)) {
            self.keyboard_mouse_active = true;
        }
        applied
    }

    fn hold_over(&mut self, held: Held, pressed: bool) {
        if self.held_over.len() >= MAX_DEFERRED {
            // Too many changes to show one per tick: give up the history
            // and let every button take the state it was last reported in.
            self.held_over.clear();
            self.keys.down = self.keys.physical;
            self.mouse.down = self.mouse.physical;
            self.notches.down = self.notches.physical;
            for pad in &mut self.pads {
                pad.buttons.down = pad.buttons.physical;
            }
            return;
        }
        self.held_over.push((held, pressed));
    }

    pub(crate) fn key(&mut self, code: KeyCode, pressed: bool) {
        if !bindable_key(code) {
            // Some key outside the vocabulary: the keyboard is in use, but
            // which key it was is unknown, so it is no control's state.
            self.keyboard_mouse_active |= pressed;
            return;
        }
        self.change(Held::Key(key_bit(code)), pressed);
    }

    pub(crate) fn mouse(&mut self, button: PointerButton, pressed: bool) {
        let Some(bit) = mouse_bit(button) else {
            return;
        };
        self.change(Held::Mouse(bit), pressed);
    }

    pub(crate) fn motion(&mut self, dx: f64, dy: f64) {
        self.motion[0] = self.motion[0].saturating_add(i64::from(q16::from_f64(dx)));
        self.motion[1] = self.motion[1].saturating_add(i64::from(q16::from_f64(dy)));
    }

    pub(crate) fn pointer(&mut self, x: f64, y: f64) {
        self.pointer = [q16::from_f64(x), q16::from_f64(y)];
    }

    pub(crate) fn wheel(&mut self, dx: f32, dy: f32) {
        let dy = i64::from(q16::from_f32(dy));
        self.wheel[0] = self.wheel[0].saturating_add(i64::from(q16::from_f32(dx)));
        self.wheel[1] = self.wheel[1].saturating_add(dy);
        self.keyboard_mouse_active = true;
        // Notches: a turn the other way discards the part-notch gathered
        // the first way, so a wheel rocked back never completes a notch
        // its last movement did not make.
        if (dy > 0 && self.notch_part < 0) || (dy < 0 && self.notch_part > 0) {
            self.notch_part = 0;
        }
        self.notch_part = self.notch_part.saturating_add(dy);
        let whole = self.notch_part / WHEEL_NOTCH;
        self.notch_part -= whole * WHEEL_NOTCH;
        let bit = if whole > 0 { WHEEL_UP } else { WHEEL_DOWN };
        for _ in 0..whole.saturating_abs().min(MAX_NOTCHES) {
            self.change(Held::Wheel(bit), true);
            self.change(Held::Wheel(bit), false);
        }
    }

    /// The keyboard and mouse stopped reporting: nothing on them is down.
    pub(crate) fn keyboard_mouse_released(&mut self) {
        self.keys.release();
        self.mouse.release();
        self.notches.release();
        self.notch_part = 0;
        self.held_over
            .retain(|(held, _)| matches!(held, Held::Pad(..)));
    }

    /// The controllers are to be treated as let go: nothing on them is
    /// down and every axis is at rest.
    pub(crate) fn pads_released(&mut self) {
        for pad in &mut self.pads {
            pad.release();
        }
        self.held_over
            .retain(|(held, _)| !matches!(held, Held::Pad(..)));
    }

    /// The window gained or lost focus.
    ///
    /// Controllers read as let go while it has none (unless background
    /// controllers are allowed), but what they report is still followed,
    /// so a stick or button held through the change reads as held again
    /// when focus returns — without a press edge.
    pub(crate) fn focus(&mut self, focused: bool) {
        let was_unfocused = self.unfocused;
        self.unfocused = !focused;
        if !focused {
            self.keyboard_mouse_released();
            if !self.background_pads {
                for pad in &mut self.pads {
                    pad.let_go();
                }
                self.held_over
                    .retain(|(held, _)| !matches!(held, Held::Pad(..)));
            }
        } else if was_unfocused && !self.background_pads {
            for pad in &mut self.pads {
                pad.take_back();
            }
        }
    }

    /// Whether the window has focus, as far as the events fed so far say.
    pub(crate) const fn focused(&self) -> bool {
        !self.unfocused
    }

    /// Whether controllers are read while the window has no focus.
    pub(crate) fn set_background_pads(&mut self, allowed: bool) {
        self.background_pads = allowed;
        if !allowed && self.unfocused {
            self.pads_released();
        }
    }

    pub(crate) const fn background_pads(&self) -> bool {
        self.background_pads
    }

    pub(crate) fn pad_event(&mut self, event: GamepadEvent) {
        let index = event.pad().index();
        if index >= PAD_COUNT {
            return;
        }
        let ignored = self.unfocused && !self.background_pads;
        let bit = 1u8 << index;
        if matches!(event, GamepadEvent::Disconnected { .. }) {
            self.missing |= bit;
        } else {
            self.missing &= !bit;
        }
        match event {
            GamepadEvent::Connected { .. } | GamepadEvent::Disconnected { .. } => {
                if let Some(pad) = self.pads.get_mut(index) {
                    pad.release();
                }
                let pad = u8::try_from(index).unwrap_or(u8::MAX);
                self.held_over
                    .retain(|(held, _)| !matches!(held, Held::Pad(at, _) if *at == pad));
            }
            GamepadEvent::Button {
                button, pressed, ..
            } => {
                if ignored {
                    if let Some(pad) = self.pads.get_mut(index) {
                        set_physical(&mut pad.buttons.physical, button.bit(), pressed);
                    }
                } else {
                    let pad = u8::try_from(index).unwrap_or(u8::MAX);
                    self.change(Held::Pad(pad, button.bit()), pressed);
                }
            }
            GamepadEvent::Axis { axis, value, .. } => {
                let Some(pad) = self.pads.get_mut(index) else {
                    return;
                };
                let limit = if axis.is_trigger() { 0 } else { -ONE };
                let new = q16::from_f32(value).clamp(limit, ONE);
                pad.reported[axis.index()] = new;
                if ignored {
                    return;
                }
                let old = pad.axes[axis.index()];
                pad.axes[axis.index()] = new;
                if new >= HALF && old < HALF {
                    pad.axis_hit |= 1 << (2 * axis.index());
                    pad.active = true;
                }
                if new <= -HALF && old > -HALF {
                    pad.axis_hit |= 1 << (2 * axis.index() + 1);
                    pad.active = true;
                }
                if new.saturating_abs() < AXIS_REST {
                    pad.axis_stale &= !(1 << axis.index());
                }
            }
        }
    }

    /// The tick is over: forget what only lasts a tick, and let the
    /// changes held over have their turn.
    pub(crate) fn end_tick(&mut self) {
        self.keys.end_tick();
        self.mouse.end_tick();
        self.notches.end_tick();
        self.motion = [0; 2];
        self.wheel = [0; 2];
        self.keyboard_mouse_active = false;
        for pad in &mut self.pads {
            pad.buttons.end_tick();
            pad.axis_hit = 0;
            pad.active = false;
        }
        let waiting = core::mem::take(&mut self.held_over);
        for (held, pressed) in waiting {
            let blocked = self.held_over.iter().any(|(other, _)| *other == held);
            if blocked || !self.apply(held, pressed) {
                self.held_over.push((held, pressed));
            }
        }
    }

    /// Ignore everything on `devices` that is down or pushed right now
    /// until it has been let go.
    pub(crate) fn suppress_held(&mut self, devices: Devices) {
        if devices.keyboard_mouse() {
            self.keys.suppress();
            self.mouse.suppress();
            self.notches.suppress();
        }
        for (pad, index) in self.pads.iter_mut().zip(0u8..) {
            if !devices.has_pad(GamepadId(index)) {
                continue;
            }
            pad.buttons.suppress();
            pad.axis_stale = 0;
            for axis in GamepadAxis::ALL {
                if pad.axes[axis.index()].saturating_abs() >= AXIS_REST {
                    pad.axis_stale |= 1 << axis.index();
                }
            }
        }
    }

    /// Ignore one control, on `devices`, until it has been let go.
    pub(crate) fn suppress_control(&mut self, control: Control, devices: Devices) {
        if control.device() != ControlDevice::Pad && !devices.keyboard_mouse() {
            return;
        }
        match control {
            Control::Key(code) if bindable_key(code) => {
                let bit = key_bit(code) & (self.keys.down | self.keys.hit | self.keys.physical);
                self.keys.stale |= bit;
            }
            Control::Mouse(button) => {
                if let Some(bit) = mouse_bit(button) {
                    let mouse = &mut self.mouse;
                    mouse.stale |= bit & (mouse.down | mouse.hit | mouse.physical);
                }
            }
            Control::WheelUp | Control::WheelDown => {
                let bit = notch_bit(control);
                let notches = &mut self.notches;
                notches.stale |= bit & (notches.down | notches.hit | notches.physical);
            }
            Control::Pad(button) => {
                for (pad, index) in self.pads.iter_mut().zip(0u8..) {
                    if !devices.has_pad(GamepadId(index)) {
                        continue;
                    }
                    let held = &mut pad.buttons;
                    held.stale |= button.bit() & (held.down | held.hit | held.physical);
                }
            }
            Control::Axis(axis) | Control::AxisPositive(axis) | Control::AxisNegative(axis) => {
                for (pad, index) in self.pads.iter_mut().zip(0u8..) {
                    if !devices.has_pad(GamepadId(index)) {
                        continue;
                    }
                    if pad.axes[axis.index()].saturating_abs() >= AXIS_REST {
                        pad.axis_stale |= 1 << axis.index();
                    }
                }
            }
            _ => {}
        }
    }

    fn pad_button(&self, button: GamepadButton, devices: Devices) -> bool {
        self.pads.iter().zip(0u8..).any(|(pad, index)| {
            devices.has_pad(GamepadId(index)) && pad.buttons.on() & button.bit() != 0
        })
    }

    fn axis_of(pad: &PadRaw, axis: GamepadAxis) -> i32 {
        if pad.axis_stale & (1 << axis.index()) != 0 {
            0
        } else {
            pad.axes[axis.index()]
        }
    }

    /// The axis value with the largest magnitude among the player's pads.
    fn pad_axis(&self, axis: GamepadAxis, devices: Devices) -> i32 {
        let mut best = 0i32;
        for (pad, index) in self.pads.iter().zip(0u8..) {
            if !devices.has_pad(GamepadId(index)) {
                continue;
            }
            let value = Self::axis_of(pad, axis);
            if value.saturating_abs() > best.saturating_abs() {
                best = value;
            }
        }
        best
    }

    /// Two axes read together from one pad: the pad among the player's
    /// whose pair is pushed furthest. A stick is one control, so its two
    /// components must come from the same hand.
    pub(crate) fn pad_pair(&self, x: GamepadAxis, y: GamepadAxis, devices: Devices) -> [i32; 2] {
        let mut best = [0i32; 2];
        let mut furthest = 0i32;
        for (pad, index) in self.pads.iter().zip(0u8..) {
            if !devices.has_pad(GamepadId(index)) {
                continue;
            }
            let pair = [Self::axis_of(pad, x), Self::axis_of(pad, y)];
            let length = q16::length(pair[0], pair[1]);
            if length > furthest {
                furthest = length;
                best = pair;
            }
        }
        best
    }

    /// A control's value this tick, as the given devices report it.
    pub(crate) fn value(&self, control: Control, devices: Devices) -> i32 {
        let keyboard_mouse = devices.keyboard_mouse();
        let mouse = |value: i32| if keyboard_mouse { value } else { 0 };
        match control {
            Control::Key(code) => {
                on(keyboard_mouse && bindable_key(code) && self.keys.on() & key_bit(code) != 0)
            }
            Control::Mouse(button) => {
                on(keyboard_mouse
                    && mouse_bit(button).is_some_and(|bit| self.mouse.on() & bit != 0))
            }
            Control::MotionX => mouse(narrow(self.motion[0])),
            Control::MotionY => mouse(narrow(self.motion[1])),
            Control::WheelX => mouse(narrow(self.wheel[0])),
            Control::WheelY => mouse(narrow(self.wheel[1])),
            Control::WheelUp | Control::WheelDown => {
                on(keyboard_mouse && self.notches.on() & notch_bit(control) != 0)
            }
            Control::PointerX => mouse(self.pointer[0]),
            Control::PointerY => mouse(self.pointer[1]),
            Control::Pad(button) => on(self.pad_button(button, devices)),
            Control::Axis(axis) => self.pad_axis(axis, devices),
            Control::AxisPositive(axis) => self.pad_axis(axis, devices).max(0),
            Control::AxisNegative(axis) => self.pad_axis(axis, devices).saturating_neg().max(0),
            Control::Unbound => 0,
        }
    }

    /// Whether `control` was newly actuated during this tick, as opposed
    /// to already being down when the tick began. Movement and scrolling
    /// only exist for the tick they happen in, so they are always new;
    /// a position never is.
    pub(crate) fn hit(&self, control: Control, devices: Devices) -> bool {
        let pad_hit = |test: &dyn Fn(&PadRaw) -> bool| {
            self.pads
                .iter()
                .zip(0u8..)
                .any(|(pad, index)| devices.has_pad(GamepadId(index)) && test(pad))
        };
        let positive = |axis: GamepadAxis| 1u16 << (2 * axis.index());
        let negative = |axis: GamepadAxis| 1u16 << (2 * axis.index() + 1);
        match control {
            Control::Key(code) => devices.keyboard_mouse() && self.keys.hit & key_bit(code) != 0,
            Control::Mouse(button) => {
                devices.keyboard_mouse()
                    && mouse_bit(button).is_some_and(|bit| self.mouse.hit & bit != 0)
            }
            Control::MotionX | Control::MotionY | Control::WheelX | Control::WheelY => {
                self.value(control, devices) != 0
            }
            Control::WheelUp | Control::WheelDown => {
                devices.keyboard_mouse() && self.notches.hit & notch_bit(control) != 0
            }
            Control::PointerX | Control::PointerY | Control::Unbound => false,
            Control::Pad(button) => pad_hit(&|pad| pad.buttons.hit & button.bit() != 0),
            Control::Axis(axis) => {
                pad_hit(&|pad| pad.axis_hit & (positive(axis) | negative(axis)) != 0)
            }
            Control::AxisPositive(axis) => pad_hit(&|pad| pad.axis_hit & positive(axis) != 0),
            Control::AxisNegative(axis) => pad_hit(&|pad| pad.axis_hit & negative(axis) != 0),
        }
    }

    /// Whether the keyboard or mouse was deliberately used this tick.
    pub(crate) fn keyboard_mouse_active(&self) -> bool {
        self.keyboard_mouse_active
            || self.motion[0].saturating_abs() >= MOTION_NOTICE
            || self.motion[1].saturating_abs() >= MOTION_NOTICE
    }

    /// Whether controller `index` was disconnected and has not been heard
    /// from since.
    pub(crate) fn pad_missing(&self, index: usize) -> bool {
        index < PAD_COUNT && self.missing & (1 << index) != 0
    }

    /// Whether controller `index` was deliberately used this tick.
    pub(crate) fn pad_active(&self, index: usize) -> bool {
        self.pads.get(index).is_some_and(|pad| pad.active)
    }

    /// Whether a key or mouse button went down this tick.
    pub(crate) fn keyboard_mouse_hit(&self) -> bool {
        self.keys.hit != 0 || self.mouse.hit != 0
    }

    /// Whether a button on controller `index` went down this tick.
    pub(crate) fn pad_hit(&self, index: usize) -> bool {
        self.pads.get(index).is_some_and(|pad| pad.buttons.hit != 0)
    }

    /// The first control that went down this tick on the given devices
    /// and passes `accept`: keys, then mouse buttons, then the wheel, then
    /// each controller's buttons and pushed axes. The order is fixed so
    /// the answer does not depend on event arrival order.
    ///
    /// With `whole` set, what is reported is a whole analog control
    /// instead of a direction: the wheel as `WheelY`/`WheelX`, a clear
    /// movement of the mouse as `MotionX`/`MotionY`, a pushed stick as
    /// `Axis`. Keys and buttons are then not reported at all.
    pub(crate) fn first_hit(
        &self,
        devices: Devices,
        whole: bool,
        accept: &dyn Fn(Control) -> bool,
    ) -> Option<Control> {
        let pick = |mut candidates: &mut dyn Iterator<Item = Control>| {
            Iterator::find(&mut candidates, |control| accept(*control))
        };
        if devices.keyboard_mouse() {
            if !whole {
                let keys = &mut all_keys()
                    .filter(|code| self.keys.hit & key_bit(*code) != 0)
                    .map(Control::Key);
                if let Some(key) = pick(keys) {
                    return Some(key);
                }
                let named = [
                    PointerButton::Left,
                    PointerButton::Right,
                    PointerButton::Middle,
                    PointerButton::Back,
                    PointerButton::Forward,
                ];
                let buttons = &mut named
                    .into_iter()
                    .chain((0..27u16).map(PointerButton::Other))
                    .filter(|button| {
                        mouse_bit(*button).is_some_and(|bit| self.mouse.hit & bit != 0)
                    })
                    .map(Control::Mouse);
                if let Some(button) = pick(buttons) {
                    return Some(button);
                }
            }
            let mut analog = [None; 3];
            if whole {
                let [x, y] = self.motion.map(i64::saturating_abs);
                analog = [
                    (self.wheel[1] != 0).then_some(Control::WheelY),
                    (self.wheel[0] != 0).then_some(Control::WheelX),
                    if x >= MOTION_HEARD && x >= y {
                        Some(Control::MotionX)
                    } else {
                        (y >= MOTION_HEARD).then_some(Control::MotionY)
                    },
                ];
            } else if self.notches.hit & WHEEL_UP != 0 {
                analog[0] = Some(Control::WheelUp);
            } else if self.notches.hit & WHEEL_DOWN != 0 {
                analog[0] = Some(Control::WheelDown);
            }
            if let Some(control) = pick(&mut analog.into_iter().flatten()) {
                return Some(control);
            }
        }
        for (pad, index) in self.pads.iter().zip(0u8..) {
            if !devices.has_pad(GamepadId(index)) {
                continue;
            }
            if !whole {
                let buttons = &mut GamepadButton::ALL
                    .into_iter()
                    .filter(|button| pad.buttons.hit & button.bit() != 0)
                    .map(Control::Pad);
                if let Some(button) = pick(buttons) {
                    return Some(button);
                }
            }
            for axis in GamepadAxis::ALL {
                let positive = pad.axis_hit & (1 << (2 * axis.index())) != 0;
                let negative = pad.axis_hit & (1 << (2 * axis.index() + 1)) != 0;
                let control = if (whole || axis.is_trigger()) && (positive || negative) {
                    Some(Control::Axis(axis))
                } else if positive {
                    Some(Control::AxisPositive(axis))
                } else if negative {
                    Some(Control::AxisNegative(axis))
                } else {
                    None
                };
                if let Some(control) = control.filter(|control| accept(*control)) {
                    return Some(control);
                }
            }
        }
        None
    }
}

/// The notch button a wheel direction reads; nought for anything else.
const fn notch_bit(control: Control) -> u8 {
    match control {
        Control::WheelUp => WHEEL_UP,
        Control::WheelDown => WHEEL_DOWN,
        _ => 0,
    }
}

fn set_physical<T: Bits>(physical: &mut T, bit: T, pressed: bool) {
    *physical = if pressed {
        *physical | bit
    } else {
        *physical & !bit
    };
}

impl Digest for Devices {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            Self::None => hasher.tag(0),
            Self::All => hasher.tag(1),
            Self::KeyboardMouse => hasher.tag(2),
            Self::Pad(pad) => {
                hasher.tag(3);
                pad.feed(hasher);
            }
            Self::KeyboardMouseAndPad(pad) => {
                hasher.tag(4);
                pad.feed(hasher);
            }
        }
    }
}

impl Digest for DeviceKind {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            Self::KeyboardMouse => hasher.tag(0),
            Self::Pad(pad) => {
                hasher.tag(1);
                pad.feed(hasher);
            }
        }
    }
}

impl<T: Digest> Digest for Buttons<T> {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            down,
            hit,
            up,
            stale,
            shown,
            physical,
        } = self;
        for bits in [down, hit, up, stale, shown, physical] {
            bits.feed(hasher);
        }
    }
}

impl Digest for Held {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            Self::Key(bit) => {
                hasher.tag(0);
                bit.feed(hasher);
            }
            Self::Mouse(bit) => {
                hasher.tag(1);
                bit.feed(hasher);
            }
            Self::Pad(pad, bit) => {
                hasher.tag(2);
                pad.feed(hasher);
                bit.feed(hasher);
            }
            Self::Wheel(bit) => {
                hasher.tag(3);
                bit.feed(hasher);
            }
        }
    }
}

impl Digest for PadRaw {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            buttons,
            axes,
            reported,
            axis_hit,
            axis_stale,
            active,
        } = self;
        buttons.feed(hasher);
        axes.feed(hasher);
        reported.feed(hasher);
        axis_hit.feed(hasher);
        axis_stale.feed(hasher);
        active.feed(hasher);
    }
}

impl Digest for Raw {
    fn feed(&self, hasher: &mut Fnv) {
        let Self {
            keys,
            mouse,
            motion,
            wheel,
            notches,
            notch_part,
            pointer,
            keyboard_mouse_active,
            pads,
            held_over,
            unfocused,
            background_pads,
            missing,
        } = self;
        keys.feed(hasher);
        mouse.feed(hasher);
        motion.feed(hasher);
        wheel.feed(hasher);
        notches.feed(hasher);
        notch_part.feed(hasher);
        pointer.feed(hasher);
        pads.feed(hasher);
        held_over.feed(hasher);
        for flag in [keyboard_mouse_active, unfocused, background_pads] {
            flag.feed(hasher);
        }
        missing.feed(hasher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_taps_between_ticks_show_as_two_presses() {
        let mut raw = Raw::default();
        let space = Control::Key(KeyCode::Space);
        for pressed in [true, false, true, false] {
            raw.key(KeyCode::Space, pressed);
        }
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(raw.value(space, Devices::All) != 0);
            raw.end_tick();
        }
        assert_eq!(seen, [true, false, true, false, false]);
    }

    #[test]
    fn a_held_key_let_go_and_pressed_again_in_one_tick_shows_the_gap() {
        let mut raw = Raw::default();
        let space = Control::Key(KeyCode::Space);
        raw.key(KeyCode::Space, true);
        raw.end_tick();
        raw.key(KeyCode::Space, false);
        raw.key(KeyCode::Space, true);
        assert_eq!(raw.value(space, Devices::All), 0);
        raw.end_tick();
        assert_eq!(raw.value(space, Devices::All), ONE);
        assert!(raw.hit(space, Devices::All));
    }

    #[test]
    fn a_flood_of_changes_is_bounded_and_ends_in_the_last_state() {
        let mut raw = Raw::default();
        for index in 0..10_000 {
            raw.key(KeyCode::KeyA, index % 2 == 0);
        }
        assert!(raw.held_over.len() <= MAX_DEFERRED);
        for _ in 0..(MAX_DEFERRED + 2) {
            raw.end_tick();
        }
        assert_eq!(raw.value(Control::Key(KeyCode::KeyA), Devices::All), 0);
    }

    #[test]
    fn huge_motion_neither_panics_nor_wraps() {
        let mut raw = Raw::default();
        raw.motion(-40_000.0, f64::INFINITY);
        raw.motion(-40_000.0, f64::NAN);
        assert!(raw.keyboard_mouse_active());
        assert_eq!(raw.value(Control::MotionX, Devices::All), i32::MIN);
        assert_eq!(raw.value(Control::MotionY, Devices::All), i32::MAX);
    }
}

#[cfg(test)]
mod coverage {
    use super::*;
    use crate::digest::check::assert_all_distinct;

    const SPACE: Control = Control::Key(KeyCode::Space);
    const SOUTH: GamepadButton = GamepadButton::South;

    fn pad_button_event(pad: u8, button: GamepadButton, pressed: bool) -> GamepadEvent {
        GamepadEvent::Button {
            pad: GamepadId(pad),
            button,
            pressed,
        }
    }

    fn pad_axis_event(pad: u8, axis: GamepadAxis, value: f32) -> GamepadEvent {
        GamepadEvent::Axis {
            pad: GamepadId(pad),
            axis,
            value,
        }
    }

    fn held_pad_entries(raw: &Raw) -> usize {
        raw.held_over
            .iter()
            .filter(|(held, _)| matches!(held, Held::Pad(..)))
            .count()
    }

    /// A pad button pressed, let go and pressed again inside one tick
    /// leaves changes waiting for later ticks.
    fn with_waiting_pad_changes() -> Raw {
        let mut raw = Raw::default();
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.pad_event(pad_button_event(0, SOUTH, false));
        raw.pad_event(pad_button_event(0, SOUTH, true));
        assert!(held_pad_entries(&raw) > 0);
        raw
    }

    #[test]
    fn pressing_a_key_already_down_shows_no_second_press() {
        let mut raw = Raw::default();
        raw.key(KeyCode::Space, true);
        raw.end_tick();
        raw.key(KeyCode::Space, true);
        assert!(!raw.hit(SPACE, Devices::All));
        assert_eq!(raw.value(SPACE, Devices::All), ONE);
    }

    #[test]
    fn releasing_a_key_that_is_up_changes_nothing() {
        let mut raw = Raw::default();
        raw.key(KeyCode::Space, false);
        assert_eq!(raw.value(SPACE, Devices::All), 0);
        assert!(!raw.keyboard_mouse_hit());
        assert_eq!(raw.held_over.len(), 0);
    }

    #[test]
    fn a_mouse_button_beyond_the_tracked_range_is_ignored() {
        let mut raw = Raw::default();
        let beyond = PointerButton::Other(27);
        raw.mouse(beyond, true);
        assert!(!raw.keyboard_mouse_hit());
        assert_eq!(raw.value(Control::Mouse(beyond), Devices::All), 0);
        assert!(!raw.hit(Control::Mouse(beyond), Devices::All));
        assert!(mouse_bit(PointerButton::Other(26)).is_some());
    }

    #[test]
    fn a_change_for_a_controller_that_does_not_exist_is_dropped() {
        let mut raw = Raw::default();
        raw.change(Held::Pad(200, 1), true);
        assert_eq!(raw.held_over.len(), 0);
        assert!(!raw.pad_hit(200));
    }

    #[test]
    fn letting_go_of_the_keyboard_keeps_waiting_controller_changes() {
        let mut raw = with_waiting_pad_changes();
        raw.key(KeyCode::Space, true);
        raw.key(KeyCode::Space, false);
        raw.key(KeyCode::Space, true);
        let before = raw.held_over.len();
        raw.keyboard_mouse_released();
        assert_eq!(raw.held_over.len(), held_pad_entries(&raw));
        assert!(raw.held_over.len() < before);
        assert_eq!(raw.value(SPACE, Devices::All), 0);
    }

    #[test]
    fn letting_go_of_the_controllers_keeps_waiting_keyboard_changes() {
        let mut raw = with_waiting_pad_changes();
        raw.key(KeyCode::Space, true);
        raw.key(KeyCode::Space, false);
        raw.key(KeyCode::Space, true);
        raw.pads_released();
        assert_eq!(held_pad_entries(&raw), 0);
        assert_ne!(raw.held_over.len(), 0);
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), 0);
    }

    #[test]
    fn losing_focus_drops_waiting_controller_changes() {
        let mut raw = with_waiting_pad_changes();
        raw.focus(false);
        assert_eq!(held_pad_entries(&raw), 0);
        assert!(!raw.focused());
        raw.focus(true);
        assert!(raw.focused());
    }

    #[test]
    fn losing_focus_keeps_controllers_when_background_use_is_allowed() {
        let mut raw = Raw::default();
        raw.set_background_pads(true);
        assert!(raw.background_pads());
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.focus(false);
        raw.end_tick();
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), ONE);
    }

    #[test]
    fn forbidding_background_pads_while_unfocused_lets_go_of_them() {
        let mut raw = Raw::default();
        raw.set_background_pads(true);
        raw.focus(false);
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.end_tick();
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), ONE);
        raw.set_background_pads(false);
        assert!(!raw.background_pads());
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), 0);
    }

    #[test]
    fn a_pad_connecting_or_leaving_forgets_its_waiting_changes_only() {
        for event in [
            GamepadEvent::Connected {
                pad: GamepadId(0),
                info: renew_event::GamepadInfo::default(),
            },
            GamepadEvent::Disconnected { pad: GamepadId(0) },
        ] {
            let mut raw = with_waiting_pad_changes();
            raw.pad_event(pad_button_event(1, SOUTH, true));
            raw.pad_event(pad_button_event(1, SOUTH, false));
            raw.pad_event(pad_button_event(1, SOUTH, true));
            for pressed in [true, false, true] {
                raw.key(KeyCode::Space, pressed);
            }
            raw.pad_event(event);
            assert_ne!(raw.held_over.len(), 0);
            let remaining: Vec<u8> = raw
                .held_over
                .iter()
                .filter_map(|(held, _)| match held {
                    Held::Pad(at, _) => Some(*at),
                    _ => None,
                })
                .collect();
            assert!(!remaining.is_empty() && remaining.iter().all(|at| *at == 1));
            assert_eq!(
                raw.value(Control::Pad(SOUTH), Devices::Pad(GamepadId(0))),
                0
            );
        }
    }

    #[test]
    fn events_for_a_slot_beyond_the_tracked_pads_are_ignored() {
        let mut raw = Raw::default();
        raw.pad_event(pad_button_event(9, SOUTH, true));
        raw.pad_event(pad_axis_event(9, GamepadAxis::LeftStickX, 1.0));
        assert!(!raw.pad_missing(9));
        assert_eq!(raw.held_over.len(), 0);
        assert!(!raw.pad_active(9));
    }

    #[test]
    fn controller_input_while_unfocused_is_remembered_but_not_shown() {
        let mut raw = Raw::default();
        raw.focus(false);
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.pad_event(pad_axis_event(0, GamepadAxis::LeftStickX, 1.0));
        raw.end_tick();
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), 0);
        assert_eq!(
            raw.value(Control::Axis(GamepadAxis::LeftStickX), Devices::All),
            0
        );
        // Focus returning shows what was held through it, as held.
        raw.focus(true);
        raw.end_tick();
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), ONE);
        assert!(!raw.hit(Control::Pad(SOUTH), Devices::All));
    }

    #[test]
    fn suppressing_a_control_hides_it_until_it_is_let_go() {
        let mut raw = Raw::default();
        raw.mouse(PointerButton::Left, true);
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.pad_event(pad_axis_event(0, GamepadAxis::LeftStickX, 1.0));
        raw.wheel(0.0, 16.0);
        let all = Devices::All;
        let left = Control::Mouse(PointerButton::Left);
        let stick = Control::Axis(GamepadAxis::LeftStickX);
        for control in [left, Control::WheelUp, Control::Pad(SOUTH), stick] {
            assert_ne!(raw.value(control, all), 0, "{control:?} before");
            raw.suppress_control(control, all);
            assert_eq!(raw.value(control, all), 0, "{control:?} after");
        }
        // A control with no state to hide is left alone.
        raw.suppress_control(Control::MotionX, all);
        raw.suppress_control(Control::Unbound, all);
        raw.mouse(PointerButton::Left, false);
        raw.pad_event(pad_button_event(0, SOUTH, false));
        raw.pad_event(pad_axis_event(0, GamepadAxis::LeftStickX, 0.0));
        raw.end_tick();
        raw.end_tick();
        raw.mouse(PointerButton::Left, true);
        assert_eq!(raw.value(left, all), ONE);
    }

    #[test]
    fn suppressing_a_keyboard_control_for_a_pad_only_player_does_nothing() {
        let mut raw = Raw::default();
        raw.mouse(PointerButton::Left, true);
        raw.key(KeyCode::Space, true);
        let pad_only = Devices::Pad(GamepadId(0));
        raw.suppress_control(Control::Mouse(PointerButton::Left), pad_only);
        raw.suppress_control(SPACE, pad_only);
        assert_eq!(raw.value(SPACE, Devices::All), ONE);
        assert_eq!(
            raw.value(Control::Mouse(PointerButton::Left), Devices::All),
            ONE
        );
    }

    #[test]
    fn suppressing_leaves_other_players_pads_alone() {
        let mut raw = Raw::default();
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.pad_event(pad_button_event(1, SOUTH, true));
        raw.pad_event(pad_axis_event(0, GamepadAxis::LeftStickX, 1.0));
        raw.pad_event(pad_axis_event(1, GamepadAxis::LeftStickX, 1.0));
        let second = Devices::Pad(GamepadId(1));
        raw.suppress_control(Control::Pad(SOUTH), second);
        raw.suppress_control(Control::AxisPositive(GamepadAxis::LeftStickX), second);
        assert_eq!(
            raw.value(Control::Pad(SOUTH), Devices::Pad(GamepadId(0))),
            ONE
        );
        assert_eq!(raw.value(Control::Pad(SOUTH), second), 0);
        let stick = Control::Axis(GamepadAxis::LeftStickX);
        assert_eq!(raw.value(stick, Devices::Pad(GamepadId(0))), ONE);
        assert_eq!(raw.value(stick, second), 0);
        raw.suppress_held(Devices::Pad(GamepadId(0)));
        assert_eq!(raw.value(stick, Devices::Pad(GamepadId(0))), 0);
        assert_eq!(
            raw.value(Control::Pad(SOUTH), Devices::Pad(GamepadId(0))),
            0
        );
    }

    #[test]
    fn the_stick_pair_comes_from_the_pad_pushed_furthest_among_the_players() {
        let mut raw = Raw::default();
        raw.pad_event(pad_axis_event(0, GamepadAxis::LeftStickX, 1.0));
        raw.pad_event(pad_axis_event(1, GamepadAxis::LeftStickX, 0.5));
        raw.pad_event(pad_axis_event(1, GamepadAxis::LeftStickY, 0.5));
        let (x, y) = (GamepadAxis::LeftStickX, GamepadAxis::LeftStickY);
        assert_eq!(raw.pad_pair(x, y, Devices::Pad(GamepadId(1))), [HALF, HALF]);
        assert_eq!(raw.pad_pair(x, y, Devices::Pad(GamepadId(2))), [0, 0]);
        assert_eq!(raw.pad_pair(x, y, Devices::All), [ONE, 0]);
    }

    #[test]
    fn mouse_and_wheel_controls_read_for_keyboard_mouse_players_only() {
        let mut raw = Raw::default();
        raw.mouse(PointerButton::Right, true);
        raw.wheel(3.0, 16.0);
        raw.motion(2.0, -3.0);
        raw.pointer(10.0, 20.0);
        let all = Devices::All;
        let pad_only = Devices::Pad(GamepadId(0));
        assert_eq!(raw.value(Control::Mouse(PointerButton::Right), all), ONE);
        assert_eq!(raw.value(Control::Mouse(PointerButton::Right), pad_only), 0);
        assert_eq!(raw.value(Control::WheelX, all), 3 * ONE);
        assert_eq!(raw.value(Control::WheelY, all), 16 * ONE);
        assert_eq!(raw.value(Control::WheelY, pad_only), 0);
        assert_eq!(raw.value(Control::MotionX, all), 2 * ONE);
        assert_eq!(raw.value(Control::MotionY, all), -3 * ONE);
        assert_eq!(raw.value(Control::PointerX, all), 10 * ONE);
        assert_eq!(raw.value(Control::PointerY, pad_only), 0);
        assert!(raw.hit(Control::Mouse(PointerButton::Right), all));
        assert!(!raw.hit(Control::Mouse(PointerButton::Right), pad_only));
        assert!(raw.hit(Control::WheelX, all));
        assert!(raw.hit(Control::WheelY, all));
        assert!(raw.hit(Control::MotionY, all));
        assert!(raw.hit(Control::WheelUp, all));
        assert!(!raw.hit(Control::WheelDown, all));
        assert!(!raw.hit(Control::WheelUp, pad_only));
        assert!(!raw.hit(Control::PointerX, all));
        assert!(!raw.hit(Control::Unbound, all));
        raw.end_tick();
        assert!(!raw.hit(Control::MotionY, all));
    }

    #[test]
    fn a_stick_half_reads_only_its_own_direction() {
        let mut raw = Raw::default();
        let x = GamepadAxis::LeftStickX;
        raw.pad_event(pad_axis_event(0, x, -1.0));
        let all = Devices::All;
        assert_eq!(raw.value(Control::AxisNegative(x), all), ONE);
        assert_eq!(raw.value(Control::AxisPositive(x), all), 0);
        assert!(raw.hit(Control::AxisNegative(x), all));
        assert!(!raw.hit(Control::AxisPositive(x), all));
        assert!(raw.hit(Control::Axis(x), all));
        raw.end_tick();
        raw.pad_event(pad_axis_event(0, x, 1.0));
        assert!(raw.hit(Control::AxisPositive(x), all));
        assert!(!raw.hit(Control::AxisNegative(x), all));
    }

    #[test]
    fn listening_for_a_whole_control_hears_mouse_motion_on_the_dominant_axis() {
        let mut raw = Raw::default();
        raw.motion(60.0, 10.0);
        assert_eq!(
            raw.first_hit(Devices::All, true, &|_| true),
            Some(Control::MotionX)
        );
        let mut raw = Raw::default();
        raw.motion(10.0, -60.0);
        assert_eq!(
            raw.first_hit(Devices::All, true, &|_| true),
            Some(Control::MotionY)
        );
        let mut raw = Raw::default();
        raw.motion(5.0, 5.0);
        assert_eq!(raw.first_hit(Devices::All, true, &|_| true), None);
    }

    #[test]
    fn a_wheel_direction_is_heard_as_a_button_and_a_whole_wheel_as_an_axis() {
        let mut raw = Raw::default();
        raw.wheel(0.0, -16.0);
        assert_eq!(
            raw.first_hit(Devices::All, false, &|_| true),
            Some(Control::WheelDown)
        );
        assert_eq!(
            raw.first_hit(Devices::All, true, &|_| true),
            Some(Control::WheelY)
        );
        assert_eq!(
            raw.first_hit(Devices::Pad(GamepadId(0)), true, &|_| true),
            None
        );
    }

    #[test]
    fn only_the_wheel_directions_have_a_notch_bit() {
        assert_eq!(notch_bit(Control::WheelUp), WHEEL_UP);
        assert_eq!(notch_bit(Control::WheelDown), WHEEL_DOWN);
        assert_eq!(notch_bit(Control::WheelY), 0);
    }

    #[test]
    fn suppressing_an_untracked_mouse_button_changes_nothing() {
        let mut raw = Raw::default();
        raw.mouse(PointerButton::Left, true);
        raw.suppress_control(Control::Mouse(PointerButton::Other(27)), Devices::All);
        assert_eq!(
            raw.value(Control::Mouse(PointerButton::Left), Devices::All),
            ONE
        );
    }

    #[test]
    fn focus_arriving_while_already_focused_changes_nothing() {
        let mut raw = Raw::default();
        raw.pad_event(pad_button_event(0, SOUTH, true));
        raw.focus(true);
        assert!(raw.focused());
        assert_eq!(raw.value(Control::Pad(SOUTH), Devices::All), ONE);
    }

    #[test]
    fn device_sets_and_held_changes_are_told_apart_by_the_digest() {
        let pad = GamepadId(0);
        assert_all_distinct(&[
            Devices::None,
            Devices::All,
            Devices::KeyboardMouse,
            Devices::Pad(pad),
            Devices::Pad(GamepadId(1)),
            Devices::KeyboardMouseAndPad(pad),
        ]);
        assert_all_distinct(&[
            DeviceKind::KeyboardMouse,
            DeviceKind::Pad(pad),
            DeviceKind::Pad(GamepadId(1)),
        ]);
        assert_all_distinct(&[
            Held::Key(1),
            Held::Key(2),
            Held::Mouse(1),
            Held::Pad(0, 1),
            Held::Pad(1, 1),
            Held::Pad(0, 2),
            Held::Wheel(1),
        ]);
    }
}
