//! Input as a game reads it: device state with two views, one per frame
//! and one per tick.
//!
//! A frame and a tick are different windows of time. A 144 Hz display
//! over a 60 Hz simulation has frames with no tick in them, and a slow
//! frame has several ticks. An edge — "the key went down" — therefore
//! has to be kept until the consumer it is meant for has seen it:
//!
//! - the **frame view** holds the edges since the previous frame's
//!   update; it is what `update` and user-interface code read;
//! - the **tick view** holds the edges since the previous *executed*
//!   tick; a press on a frame with no tick waits for the next one, and a
//!   frame that runs three ticks shows the press to the first only.
//!   While the simulation stands still — paused, or its time scale at
//!   zero — the tick view is not fed at all: that input is the pause
//!   menu's. When it resumes the tick view is brought up to date with
//!   the net change: a key let go meanwhile is released, a key now held
//!   is pressed, a key tapped in between leaves nothing.
//!
//! [`Input`]'s own queries answer from the tick view while a tick is
//! executing and from the frame view otherwise, so the same call is
//! right in both places.

use core::any::Any;

use renew_event::{
    GamepadAxis, GamepadButton, GamepadEvent, GamepadId, GamepadInfo, KeyCode, PointerButton,
    RumbleRequest, WindowEvent,
};
use renew_input::{Binding, InputMap};

/// How many controllers are tracked.
const PADS: usize = 4;

/// One controller as a view sees it: button bit sets and axis values.
#[derive(Debug, Default, Clone, Copy)]
struct PadView {
    connected: bool,
    info: GamepadInfo,
    down: u32,
    pressed: u32,
    released: u32,
    axes: [f32; 6],
}

/// One view of the devices: what is down, and what changed during the
/// view's window.
#[derive(Debug, Default)]
pub struct InputView {
    pads: [PadView; PADS],
    keys_down: Vec<KeyCode>,
    keys_pressed: Vec<KeyCode>,
    keys_released: Vec<KeyCode>,
    buttons_down: Vec<PointerButton>,
    buttons_pressed: Vec<PointerButton>,
    buttons_released: Vec<PointerButton>,
    pointer: Option<[f32; 2]>,
    pointer_delta: [f32; 2],
    wheel: [f32; 2],
    text: String,
    events: Vec<WindowEvent>,
    pad_events: Vec<GamepadEvent>,
    /// The arrival order of `events` and `pad_events` together: `true`
    /// where the next event came from a controller.
    from_pad: Vec<bool>,
}

/// Insert into a small sorted set; `true` when it was not there.
fn insert<T: Ord + Copy>(set: &mut Vec<T>, value: T) -> bool {
    match set.binary_search(&value) {
        Ok(_) => false,
        Err(at) => {
            set.insert(at, value);
            true
        }
    }
}

/// Remove from a small sorted set; `true` when it was there.
fn remove<T: Ord + Copy>(set: &mut Vec<T>, value: T) -> bool {
    match set.binary_search(&value) {
        Ok(at) => {
            set.remove(at);
            true
        }
        Err(_) => false,
    }
}

impl InputView {
    /// Fold one event into the view. `background_pads`: controllers
    /// keep what they hold when focus is lost.
    fn apply(&mut self, event: WindowEvent, background_pads: bool) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "pixel coordinates and motion deltas are presentation values"
        )]
        match event {
            WindowEvent::Key {
                code,
                pressed: true,
                repeat: false,
            } => {
                if insert(&mut self.keys_down, code) {
                    insert(&mut self.keys_pressed, code);
                }
            }
            WindowEvent::Key {
                code,
                pressed: false,
                ..
            } => {
                if remove(&mut self.keys_down, code) {
                    insert(&mut self.keys_released, code);
                }
            }
            WindowEvent::PointerButton {
                button,
                pressed: true,
            } => {
                if insert(&mut self.buttons_down, button) {
                    insert(&mut self.buttons_pressed, button);
                }
            }
            WindowEvent::PointerButton {
                button,
                pressed: false,
            } => {
                if remove(&mut self.buttons_down, button) {
                    insert(&mut self.buttons_released, button);
                }
            }
            WindowEvent::PointerMoved { x, y } => self.pointer = Some([x as f32, y as f32]),
            WindowEvent::PointerMotion { dx, dy } => {
                self.pointer_delta[0] += dx as f32;
                self.pointer_delta[1] += dy as f32;
            }
            WindowEvent::Wheel { dx, dy } => {
                self.wheel[0] += dx;
                self.wheel[1] += dy;
            }
            WindowEvent::TextEntered { ch } => {
                if let Some(ch) = char::from_u32(ch) {
                    self.text.push(ch);
                }
            }
            WindowEvent::Focused(false) => self.release_all(!background_pads),
            _ => {}
        }
        if is_input(&event) || matches!(event, WindowEvent::Focused(_)) {
            self.events.push(event);
            self.from_pad.push(false);
        }
    }

    /// Fold one controller event into the view.
    fn apply_pad(&mut self, event: GamepadEvent) {
        let Some(pad) = self.pads.get_mut(event.pad().index()) else {
            return;
        };
        self.pad_events.push(event);
        self.from_pad.push(true);
        match event {
            GamepadEvent::Connected { info, .. } => {
                *pad = PadView {
                    connected: true,
                    info,
                    ..PadView::default()
                };
            }
            GamepadEvent::Disconnected { .. } => {
                // Whatever was held is let go, as an edge.
                pad.released |= pad.down;
                pad.down = 0;
                pad.axes = [0.0; 6];
                pad.connected = false;
            }
            GamepadEvent::Button {
                button, pressed, ..
            } => {
                let bit = button.bit();
                if pressed && pad.down & bit == 0 {
                    pad.pressed |= bit;
                    pad.down |= bit;
                } else if !pressed && pad.down & bit != 0 {
                    pad.released |= bit;
                    pad.down &= !bit;
                }
            }
            GamepadEvent::Axis { axis, value, .. } => {
                if let Some(slot) = pad.axes.get_mut(axis.index()) {
                    *slot = value;
                }
            }
        }
    }

    fn pad(&self, pad: GamepadId) -> PadView {
        self.pads.get(pad.index()).copied().unwrap_or_default()
    }

    /// Whether a controller is connected in this slot.
    #[must_use]
    pub fn pad_connected(&self, pad: GamepadId) -> bool {
        self.pad(pad).connected
    }

    /// The lowest connected controller slot, if any.
    #[must_use]
    pub fn first_pad(&self) -> Option<GamepadId> {
        (0..PADS)
            .filter_map(|slot| u8::try_from(slot).ok().map(GamepadId))
            .find(|pad| self.pad_connected(*pad))
    }

    /// Whether the controller button is down now.
    #[must_use]
    pub fn pad_down(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.pad(pad).down & button.bit() != 0
    }

    /// Whether the controller button went down during this view's window.
    #[must_use]
    pub fn pad_pressed(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.pad(pad).pressed & button.bit() != 0
    }

    /// Whether the controller button came up during this view's window.
    #[must_use]
    pub fn pad_released(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.pad(pad).released & button.bit() != 0
    }

    /// A controller axis as the platform reports it: sticks in
    /// `-1..=1` (+X right, +Y up), triggers in `0..=1`. No dead zone is
    /// applied here; the action layer has processors for that.
    #[must_use]
    pub fn pad_axis(&self, pad: GamepadId, axis: GamepadAxis) -> f32 {
        self.pad(pad)
            .axes
            .get(axis.index())
            .copied()
            .unwrap_or_default()
    }

    /// The left stick as `[x, y]`.
    #[must_use]
    pub fn pad_left_stick(&self, pad: GamepadId) -> [f32; 2] {
        [
            self.pad_axis(pad, GamepadAxis::LeftStickX),
            self.pad_axis(pad, GamepadAxis::LeftStickY),
        ]
    }

    /// The right stick as `[x, y]`.
    #[must_use]
    pub fn pad_right_stick(&self, pad: GamepadId) -> [f32; 2] {
        [
            self.pad_axis(pad, GamepadAxis::RightStickX),
            self.pad_axis(pad, GamepadAxis::RightStickY),
        ]
    }

    /// The controller events of this view's window, in arrival order —
    /// for the per-tick view, exactly what the simulation's controllers
    /// were told before this tick (what `ActionsPlugin` feeds its layer).
    #[must_use]
    pub fn pad_events(&self) -> &[GamepadEvent] {
        &self.pad_events
    }

    /// Hand every window and controller event of this view's window to
    /// `each`, interleaved in the order they arrived — what a
    /// consumer that hears both (the action layer) needs, since a focus
    /// change and a press in one window mean different things in the
    /// two orders.
    pub(crate) fn for_each_event(&self, mut each: impl FnMut(crate::event::Event)) {
        let (mut windows, mut pads) = (self.events.iter(), self.pad_events.iter());
        for from_pad in &self.from_pad {
            if *from_pad {
                if let Some(event) = pads.next() {
                    each(crate::event::Event::Gamepad(*event));
                }
            } else if let Some(event) = windows.next() {
                each(crate::event::Event::Window(*event));
            }
        }
    }

    /// Close the view's window: edges and accumulated motion are
    /// cleared, what is held stays held. Buffers keep their capacity.
    fn end(&mut self) {
        for pad in &mut self.pads {
            pad.pressed = 0;
            pad.released = 0;
        }
        self.keys_pressed.clear();
        self.keys_released.clear();
        self.buttons_pressed.clear();
        self.buttons_released.clear();
        self.pointer_delta = [0.0; 2];
        self.wheel = [0.0; 2];
        self.text.clear();
        self.events.clear();
        self.pad_events.clear();
        self.from_pad.clear();
    }

    /// Forget everything held, reporting each as released: keys, pointer
    /// buttons, and — with `pads` — controller buttons, whose axes go
    /// back to rest. Controllers stay connected.
    fn release_all(&mut self, pads: bool) {
        for key in core::mem::take(&mut self.keys_down) {
            insert(&mut self.keys_released, key);
        }
        for button in core::mem::take(&mut self.buttons_down) {
            insert(&mut self.buttons_released, button);
        }
        if pads {
            for pad in &mut self.pads {
                pad.released |= pad.down;
                pad.down = 0;
                pad.axes = [0.0; 6];
            }
        }
    }

    /// Whether the key is down now.
    #[must_use]
    pub fn key_down(&self, key: KeyCode) -> bool {
        self.keys_down.binary_search(&key).is_ok()
    }

    /// Whether the key went down during this view's window.
    #[must_use]
    pub fn key_pressed(&self, key: KeyCode) -> bool {
        self.keys_pressed.binary_search(&key).is_ok()
    }

    /// Whether the key came up during this view's window.
    #[must_use]
    pub fn key_released(&self, key: KeyCode) -> bool {
        self.keys_released.binary_search(&key).is_ok()
    }

    /// Whether the pointer button is down now.
    #[must_use]
    pub fn button_down(&self, button: PointerButton) -> bool {
        self.buttons_down.binary_search(&button).is_ok()
    }

    /// Whether the pointer button went down during this view's window.
    #[must_use]
    pub fn button_pressed(&self, button: PointerButton) -> bool {
        self.buttons_pressed.binary_search(&button).is_ok()
    }

    /// Whether the pointer button came up during this view's window.
    #[must_use]
    pub fn button_released(&self, button: PointerButton) -> bool {
        self.buttons_released.binary_search(&button).is_ok()
    }

    /// `-1`, `0` or `+1` from two keys; both held is `0`.
    #[must_use]
    pub fn axis(&self, negative: KeyCode, positive: KeyCode) -> f32 {
        f32::from(i8::from(self.key_down(positive)) - i8::from(self.key_down(negative)))
    }

    /// Where the pointer is, in physical pixels from the window's
    /// top-left; `None` until it has moved inside the window, and again
    /// once the cursor leaves it (per tick under the pause rule, like any
    /// input; a recording holds the leaving as `leave`).
    #[must_use]
    pub fn pointer(&self) -> Option<[f32; 2]> {
        self.pointer
    }

    /// Raw device motion accumulated over this view's window, right and
    /// down positive, in the platform's units. For mouse look: multiply
    /// by a sensitivity, never compare with [`InputView::pointer`].
    #[must_use]
    pub fn pointer_delta(&self) -> [f32; 2] {
        self.pointer_delta
    }

    /// Wheel movement accumulated over this view's window.
    #[must_use]
    pub fn wheel(&self) -> [f32; 2] {
        self.wheel
    }

    /// Characters typed during this view's window.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The raw input events of this view's window, in arrival order.
    #[must_use]
    pub fn events(&self) -> &[WindowEvent] {
        &self.events
    }

    /// Whether any key went down during this view's window.
    #[must_use]
    pub fn any_key_pressed(&self) -> bool {
        !self.keys_pressed.is_empty()
    }

    /// The keys that are down now, in key order.
    #[must_use]
    pub fn keys_down(&self) -> &[KeyCode] {
        &self.keys_down
    }
}

/// Whether an event is device input (as opposed to window management).
pub(crate) fn is_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Key { .. }
            | WindowEvent::PointerMotion { .. }
            | WindowEvent::PointerMoved { .. }
            | WindowEvent::PointerButton { .. }
            | WindowEvent::Wheel { .. }
            | WindowEvent::TextEntered { .. }
            | WindowEvent::Touch { .. }
    )
}

/// A pair of action maps for one action type, type-erased so [`Input`]
/// can hold any number of them.
trait ActionSlot: Any {
    fn handle_frame(&mut self, event: WindowEvent);
    fn handle_tick(&mut self, event: WindowEvent);
    fn end_tick(&mut self);
    fn end_frame(&mut self);
    fn release_all(&mut self);
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// The same bindings twice: one map whose edges last a tick, one whose
/// edges last a frame.
struct ActionMaps<A> {
    tick: InputMap<A>,
    frame: InputMap<A>,
}

impl<A: Copy + Eq + 'static> ActionSlot for ActionMaps<A> {
    fn handle_frame(&mut self, event: WindowEvent) {
        if event == WindowEvent::Focused(false) {
            self.frame.release_all();
        }
        self.frame.handle(event);
    }

    fn handle_tick(&mut self, event: WindowEvent) {
        if event == WindowEvent::Focused(false) {
            self.tick.release_all();
        }
        self.tick.handle(event);
    }

    fn end_tick(&mut self) {
        self.tick.advance();
    }

    fn end_frame(&mut self) {
        self.frame.advance();
    }

    fn release_all(&mut self) {
        self.tick.release_all();
        self.frame.release_all();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// The devices, as the current phase should see them. Reached as
/// `ctx.input`.
///
/// Every query answers from the tick view while a tick is executing and
/// from the frame view otherwise; [`Input::tick_view`] and
/// [`Input::frame_view`] name one explicitly.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts: the phase, focus on each side, a pending stop"
)]
pub struct Input {
    frame: InputView,
    tick: InputView,
    in_tick: bool,
    focused: bool,
    /// Focus as the per-tick side last heard it.
    tick_focused: bool,
    /// Controllers are heard while unfocused, so focus loss leaves what
    /// they hold alone.
    background_pads: bool,
    actions: Vec<Box<dyn ActionSlot>>,
    /// Scripted events waiting for the framework to deliver them.
    injected: Vec<WindowEvent>,
    injected_pads: Vec<GamepadEvent>,
    /// Rumble the game asked for this frame.
    rumble: Vec<RumbleRequest>,
    stop_rumble: bool,
}

impl core::fmt::Debug for Input {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Input")
            .field("frame", &self.frame)
            .field("tick", &self.tick)
            .field("in_tick", &self.in_tick)
            .field("focused", &self.focused)
            .field("action_types", &self.actions.len())
            .finish_non_exhaustive()
    }
}

impl Input {
    pub(crate) fn new() -> Self {
        Self {
            focused: true,
            tick_focused: true,
            ..Self::default()
        }
    }

    /// The view the current phase reads.
    fn view(&self) -> &InputView {
        if self.in_tick {
            &self.tick
        } else {
            &self.frame
        }
    }

    /// Fold one event into both views and every action map.
    pub(crate) fn fold(&mut self, event: WindowEvent) {
        self.fold_frame(event);
        self.fold_tick(event);
    }

    /// Fold one event into the per-frame side only: the frame view and
    /// the per-frame action maps. What the simulation reads is left as
    /// it was — the route for input that arrives while it stands still.
    ///
    /// Losing focus releases everything held: the OS delivers no key-up
    /// for a key released while another window has focus, and without
    /// that a player who switches away mid-jump comes back still
    /// jumping.
    pub(crate) fn fold_frame(&mut self, event: WindowEvent) {
        if let WindowEvent::Focused(focused) = event {
            self.focused = focused;
        }
        self.frame.apply(event, self.background_pads);
        for slot in &mut self.actions {
            slot.handle_frame(event);
        }
    }

    /// Fold one event into the per-tick side only: the tick view and
    /// the per-tick action maps.
    pub(crate) fn fold_tick(&mut self, event: WindowEvent) {
        if let WindowEvent::Focused(focused) = event {
            self.tick_focused = focused;
        }
        self.tick.apply(event, self.background_pads);
        for slot in &mut self.actions {
            slot.handle_tick(event);
        }
    }

    /// The events that bring the per-tick side up to date with the
    /// devices after a stretch in which it was not fed: one release for
    /// everything let go meanwhile, one press for everything now held,
    /// where the pointer is, and whether focus changed. A key tapped in
    /// between leaves nothing — the simulation sees the net change.
    pub(crate) fn tick_resync(&self, out: &mut Vec<WindowEvent>) {
        let key = |code, pressed| WindowEvent::Key {
            code,
            pressed,
            repeat: false,
        };
        for code in &self.tick.keys_down {
            if !self.frame.key_down(*code) {
                out.push(key(*code, false));
            }
        }
        for button in &self.tick.buttons_down {
            if !self.frame.button_down(*button) {
                out.push(WindowEvent::PointerButton {
                    button: *button,
                    pressed: false,
                });
            }
        }
        if self.tick_focused != self.focused {
            out.push(WindowEvent::Focused(self.focused));
        }
        for code in &self.frame.keys_down {
            if !self.tick.key_down(*code) {
                out.push(key(*code, true));
            }
        }
        for button in &self.frame.buttons_down {
            if !self.tick.button_down(*button) {
                out.push(WindowEvent::PointerButton {
                    button: *button,
                    pressed: true,
                });
            }
        }
        if let Some([x, y]) = self.frame.pointer
            && self.tick.pointer != self.frame.pointer
        {
            out.push(WindowEvent::PointerMoved {
                x: f64::from(x),
                y: f64::from(y),
            });
        }
    }

    /// Fold one controller event into both views.
    pub(crate) fn fold_pad(&mut self, event: GamepadEvent) {
        self.frame.apply_pad(event);
        self.tick.apply_pad(event);
    }

    /// Fold one controller event into the frame view only: the route for
    /// controller input that arrives while the simulation stands still.
    pub(crate) fn fold_pad_frame(&mut self, event: GamepadEvent) {
        self.frame.apply_pad(event);
    }

    /// Fold one controller event into the tick view only.
    pub(crate) fn fold_pad_tick(&mut self, event: GamepadEvent) {
        self.tick.apply_pad(event);
    }

    /// The controller half of [`Input::tick_resync`]: the events that
    /// bring the tick view's controllers up to date with the frame view's
    /// — connections, releases, presses, then axes that moved. A button
    /// tapped while the simulation stood still leaves nothing.
    pub(crate) fn tick_resync_pads(&self, out: &mut Vec<GamepadEvent>) {
        for (slot, (tick, frame)) in self.tick.pads.iter().zip(&self.frame.pads).enumerate() {
            let Ok(index) = u8::try_from(slot) else {
                continue;
            };
            let pad = GamepadId(index);
            if tick.connected && !frame.connected {
                out.push(GamepadEvent::Disconnected { pad });
                continue;
            }
            if !frame.connected {
                continue;
            }
            if !tick.connected {
                out.push(GamepadEvent::Connected {
                    pad,
                    info: frame.info,
                });
            }
            // A slot that was (re)connected starts from rest on the tick
            // side, exactly as `apply_pad` leaves it.
            let (held, axes) = if tick.connected {
                (tick.down, tick.axes)
            } else {
                (0, [0.0; 6])
            };
            for button in GamepadButton::ALL {
                let bit = button.bit();
                if held & bit != 0 && frame.down & bit == 0 {
                    out.push(GamepadEvent::Button {
                        pad,
                        button,
                        pressed: false,
                    });
                }
            }
            for button in GamepadButton::ALL {
                let bit = button.bit();
                if frame.down & bit != 0 && held & bit == 0 {
                    out.push(GamepadEvent::Button {
                        pad,
                        button,
                        pressed: true,
                    });
                }
            }
            for axis in GamepadAxis::ALL {
                let index = axis.index();
                let (Some(was), Some(now)) = (axes.get(index), frame.axes.get(index)) else {
                    continue;
                };
                if was.to_bits() != now.to_bits() {
                    out.push(GamepadEvent::Axis {
                        pad,
                        axis,
                        value: *now,
                    });
                }
            }
        }
    }

    /// Hear controllers while unfocused ([`crate::AppConfig::controllers_when_unfocused`]):
    /// focus loss then leaves their buttons and axes as they are.
    pub(crate) fn set_background_pads(&mut self, allowed: bool) {
        self.background_pads = allowed;
    }

    /// Whether controllers are heard while unfocused.
    pub(crate) fn background_pads(&self) -> bool {
        self.background_pads
    }

    /// Take the scripted window events queued by [`Input::inject`].
    pub(crate) fn take_injected(&mut self) -> Vec<WindowEvent> {
        core::mem::take(&mut self.injected)
    }

    /// Take the scripted controller events queued by
    /// [`Input::inject_gamepad`].
    pub(crate) fn take_injected_pads(&mut self) -> Vec<GamepadEvent> {
        core::mem::take(&mut self.injected_pads)
    }

    /// Hand back a drained buffer so its capacity is reused.
    pub(crate) fn restore_injected(&mut self, mut events: Vec<WindowEvent>) {
        if self.injected.is_empty() {
            events.clear();
            self.injected = events;
        }
    }

    /// Whether anything scripted is waiting.
    pub(crate) fn has_injected(&self) -> bool {
        !self.injected.is_empty() || !self.injected_pads.is_empty()
    }

    /// Move this frame's rumble requests into `out`; returns whether a
    /// stop of every motor was asked for as well.
    #[cfg(all(feature = "window", feature = "gamepad"))]
    pub(crate) fn drain_rumble(&mut self, out: &mut Vec<RumbleRequest>) -> bool {
        out.append(&mut self.rumble);
        core::mem::take(&mut self.stop_rumble)
    }

    /// The cursor left the window: the per-frame side has no pointer
    /// position until it moves inside again.
    pub(crate) fn pointer_left_frame(&mut self) {
        self.frame.pointer = None;
    }

    /// The per-tick side hears that the cursor left (a recording holds it
    /// as `leave`): inside a tick `pointer()` is `None` until it moves
    /// inside again.
    pub(crate) fn pointer_left_tick(&mut self) {
        self.tick.pointer = None;
    }

    /// The cursor left while the per-tick side was not being fed: what
    /// `thaw` must tell it besides [`Input::tick_resync`].
    pub(crate) fn pointer_left_meanwhile(&self) -> bool {
        self.frame.pointer.is_none() && self.tick.pointer.is_some()
    }

    /// Drop rumble requests nothing took: a run without controllers.
    pub(crate) fn discard_rumble(&mut self) {
        self.rumble.clear();
        self.stop_rumble = false;
    }

    pub(crate) fn begin_tick(&mut self) {
        self.in_tick = true;
    }

    /// A tick executed: its edges are spent.
    pub(crate) fn end_tick(&mut self) {
        self.in_tick = false;
        self.tick.end();
        for slot in &mut self.actions {
            slot.end_tick();
        }
    }

    /// The frame's update ran: its edges are spent.
    pub(crate) fn end_frame(&mut self) {
        self.frame.end();
        for slot in &mut self.actions {
            slot.end_frame();
        }
    }

    /// Whether the key is down now.
    #[must_use]
    pub fn key_down(&self, key: KeyCode) -> bool {
        self.view().key_down(key)
    }

    /// Whether the key went down this tick (inside a tick) or this frame.
    #[must_use]
    pub fn key_pressed(&self, key: KeyCode) -> bool {
        self.view().key_pressed(key)
    }

    /// Whether the key came up this tick (inside a tick) or this frame.
    #[must_use]
    pub fn key_released(&self, key: KeyCode) -> bool {
        self.view().key_released(key)
    }

    /// Whether the pointer button is down now.
    #[must_use]
    pub fn button_down(&self, button: PointerButton) -> bool {
        self.view().button_down(button)
    }

    /// Whether the pointer button went down this tick or frame.
    #[must_use]
    pub fn button_pressed(&self, button: PointerButton) -> bool {
        self.view().button_pressed(button)
    }

    /// Whether the pointer button came up this tick or frame.
    #[must_use]
    pub fn button_released(&self, button: PointerButton) -> bool {
        self.view().button_released(button)
    }

    /// `-1`, `0` or `+1` from two keys; both held is `0`.
    #[must_use]
    pub fn axis(&self, negative: KeyCode, positive: KeyCode) -> f32 {
        self.view().axis(negative, positive)
    }

    /// Where the pointer is, in physical pixels from the window's
    /// top-left; `None` until it has moved inside the window, and again
    /// once the cursor leaves it (per tick under the pause rule, like any
    /// input; a recording holds the leaving as `leave`).
    #[must_use]
    pub fn pointer(&self) -> Option<[f32; 2]> {
        self.view().pointer()
    }

    /// Raw device motion accumulated this tick or frame (mouse look).
    #[must_use]
    pub fn pointer_delta(&self) -> [f32; 2] {
        self.view().pointer_delta()
    }

    /// Wheel movement accumulated this tick or frame.
    #[must_use]
    pub fn wheel(&self) -> [f32; 2] {
        self.view().wheel()
    }

    /// Characters typed this tick or frame.
    #[must_use]
    pub fn text(&self) -> &str {
        self.view().text()
    }

    /// The raw input events of this tick or frame, in arrival order —
    /// what a user-interface tree or another input layer is fed.
    #[must_use]
    pub fn events(&self) -> &[WindowEvent] {
        self.view().events()
    }

    /// Whether any key went down this tick or frame.
    #[must_use]
    pub fn any_key_pressed(&self) -> bool {
        self.view().any_key_pressed()
    }

    /// Whether the window has keyboard focus (always true without one).
    #[must_use]
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Whether a controller is connected in this slot.
    #[must_use]
    pub fn pad_connected(&self, pad: GamepadId) -> bool {
        self.view().pad_connected(pad)
    }

    /// The lowest connected controller slot, if any.
    #[must_use]
    pub fn first_pad(&self) -> Option<GamepadId> {
        self.view().first_pad()
    }

    /// Whether the controller button is down now.
    #[must_use]
    pub fn pad_down(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.view().pad_down(pad, button)
    }

    /// Whether the controller button went down this tick or frame.
    #[must_use]
    pub fn pad_pressed(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.view().pad_pressed(pad, button)
    }

    /// Whether the controller button came up this tick or frame.
    #[must_use]
    pub fn pad_released(&self, pad: GamepadId, button: GamepadButton) -> bool {
        self.view().pad_released(pad, button)
    }

    /// A controller axis: sticks in `-1..=1` (+X right, +Y up),
    /// triggers in `0..=1`, as reported — no dead zone.
    #[must_use]
    pub fn pad_axis(&self, pad: GamepadId, axis: GamepadAxis) -> f32 {
        self.view().pad_axis(pad, axis)
    }

    /// The left stick as `[x, y]`.
    #[must_use]
    pub fn pad_left_stick(&self, pad: GamepadId) -> [f32; 2] {
        self.view().pad_left_stick(pad)
    }

    /// The right stick as `[x, y]`.
    #[must_use]
    pub fn pad_right_stick(&self, pad: GamepadId) -> [f32; 2] {
        self.view().pad_right_stick(pad)
    }

    /// Run a controller's motors. Requests are handed to the platform
    /// at the end of the frame and expire by themselves after their
    /// duration; a run without controllers ignores them.
    pub fn rumble(&mut self, request: RumbleRequest) {
        self.rumble.push(request);
    }

    /// Stop every controller's motors at the end of the frame. The
    /// framework does this itself when the window loses focus and when
    /// the run ends.
    pub fn stop_rumble(&mut self) {
        self.rumble.clear();
        self.stop_rumble = true;
    }

    /// The per-frame view, whatever phase is running.
    #[must_use]
    pub fn frame_view(&self) -> &InputView {
        &self.frame
    }

    /// The per-tick view, whatever phase is running.
    #[must_use]
    pub fn tick_view(&self) -> &InputView {
        &self.tick
    }

    fn maps<A: Copy + Eq + 'static>(&self) -> Option<&ActionMaps<A>> {
        self.actions
            .iter()
            .find_map(|slot| slot.as_any().downcast_ref::<ActionMaps<A>>())
    }

    fn maps_mut<A: Copy + Eq + 'static>(&mut self) -> Option<&mut ActionMaps<A>> {
        self.actions
            .iter_mut()
            .find_map(|slot| slot.as_any_mut().downcast_mut::<ActionMaps<A>>())
    }

    /// Bind a physical input to one of the game's named actions.
    ///
    /// `A` is the game's own action enum. Several inputs bound to one
    /// action are an OR; binding an input again replaces its action.
    pub fn bind<A: Copy + Eq + 'static>(&mut self, binding: Binding, action: A) {
        if self.maps::<A>().is_none() {
            self.actions.push(Box::new(ActionMaps::<A> {
                tick: InputMap::new(),
                frame: InputMap::new(),
            }));
        }
        if let Some(maps) = self.maps_mut::<A>() {
            maps.tick.bind(binding, action);
            maps.frame.bind(binding, action);
        }
    }

    /// The action map for `A` that matches the current phase: per-tick
    /// edges inside a tick, per-frame edges elsewhere. `None` until
    /// something was bound for `A`.
    #[must_use]
    pub fn actions<A: Copy + Eq + 'static>(&self) -> Option<&InputMap<A>> {
        let in_tick = self.in_tick;
        self.maps::<A>()
            .map(|maps| if in_tick { &maps.tick } else { &maps.frame })
    }

    /// Apply `configure` to both of `A`'s action maps (the per-tick and
    /// the per-frame one), creating them if needed — for anything
    /// [`Input::bind`] does not cover.
    pub fn configure_actions<A: Copy + Eq + 'static>(
        &mut self,
        mut configure: impl FnMut(&mut InputMap<A>),
    ) {
        if self.maps::<A>().is_none() {
            self.actions.push(Box::new(ActionMaps::<A> {
                tick: InputMap::new(),
                frame: InputMap::new(),
            }));
        }
        if let Some(maps) = self.maps_mut::<A>() {
            configure(&mut maps.tick);
            configure(&mut maps.frame);
        }
    }

    /// Whether the action is held.
    #[must_use]
    pub fn held<A: Copy + Eq + 'static>(&self, action: A) -> bool {
        self.actions::<A>().is_some_and(|map| map.held(action))
    }

    /// Whether the action became held this tick or frame.
    #[must_use]
    pub fn just_pressed<A: Copy + Eq + 'static>(&self, action: A) -> bool {
        self.actions::<A>()
            .is_some_and(|map| map.just_pressed(action))
    }

    /// Whether the action stopped being held this tick or frame.
    #[must_use]
    pub fn just_released<A: Copy + Eq + 'static>(&self, action: A) -> bool {
        self.actions::<A>()
            .is_some_and(|map| map.just_released(action))
    }

    /// Forget everything held, reporting each key, button and action as
    /// released. The framework does this when the window loses focus.
    pub fn release_all(&mut self) {
        self.frame.release_all(true);
        self.tick.release_all(true);
        for slot in &mut self.actions {
            slot.release_all();
        }
    }

    /// Queue one event to be delivered as if the window had sent it:
    /// scripted input for tests, demos and attract modes.
    ///
    /// Delivery is the framework's, at the next point events are taken —
    /// before the next tick, or the start of the next frame — and it is
    /// complete: the event is folded into both views and every action
    /// map, handed to the event handlers and the game, and written to a
    /// recording. While a trace is being replayed it is dropped, like
    /// live input: the trace already holds it.
    pub fn inject(&mut self, event: WindowEvent) {
        self.injected.push(event);
    }

    /// Queue one controller event, on the same terms as
    /// [`Input::inject`] (controller events are not part of a
    /// recording).
    pub fn inject_gamepad(&mut self, event: GamepadEvent) {
        self.injected_pads.push(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, pressed: bool) -> WindowEvent {
        WindowEvent::Key {
            code,
            pressed,
            repeat: false,
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Action {
        Jump,
    }

    #[test]
    fn a_press_on_a_frame_with_no_tick_waits_for_the_next_tick() {
        let mut input = Input::new();
        input.bind(Binding::key(KeyCode::Space), Action::Jump);
        input.fold(key(KeyCode::Space, true));
        // Frame one: update sees the edge, no tick runs.
        assert!(input.key_pressed(KeyCode::Space));
        assert!(input.just_pressed(Action::Jump));
        input.end_frame();
        // Frame two: the frame edge is gone, the tick still gets it.
        assert!(!input.key_pressed(KeyCode::Space));
        input.begin_tick();
        assert!(input.key_pressed(KeyCode::Space));
        assert!(input.just_pressed(Action::Jump));
        input.end_tick();
        // A second catch-up tick in the same frame sees a hold, no edge.
        input.begin_tick();
        assert!(!input.key_pressed(KeyCode::Space));
        assert!(!input.just_pressed(Action::Jump));
        assert!(input.key_down(KeyCode::Space) && input.held(Action::Jump));
        input.end_tick();
    }

    #[test]
    fn a_tap_inside_one_window_reports_both_edges_and_no_hold() {
        let mut input = Input::new();
        input.fold(key(KeyCode::KeyA, true));
        input.fold(key(KeyCode::KeyA, false));
        assert!(input.key_pressed(KeyCode::KeyA));
        assert!(input.key_released(KeyCode::KeyA));
        assert!(!input.key_down(KeyCode::KeyA));
    }

    #[test]
    fn repeats_are_not_presses_and_motion_accumulates_per_view() {
        let mut input = Input::new();
        input.fold(key(KeyCode::KeyW, true));
        input.end_frame();
        input.fold(WindowEvent::Key {
            code: KeyCode::KeyW,
            pressed: true,
            repeat: true,
        });
        assert!(!input.key_pressed(KeyCode::KeyW));
        input.fold(WindowEvent::PointerMotion { dx: 2.0, dy: -1.0 });
        input.fold(WindowEvent::PointerMotion { dx: 3.0, dy: 0.5 });
        assert_eq!(input.pointer_delta(), [5.0, -0.5]);
        input.end_frame();
        assert_eq!(input.pointer_delta(), [0.0, 0.0]);
        assert_eq!(input.tick_view().pointer_delta(), [5.0, -0.5]);
        assert_eq!(input.axis(KeyCode::KeyS, KeyCode::KeyW), 1.0);
    }

    #[test]
    fn focus_loss_releases_everything_as_edges() {
        let mut input = Input::new();
        input.bind(Binding::key(KeyCode::Space), Action::Jump);
        input.fold(key(KeyCode::Space, true));
        input.end_frame();
        input.fold(WindowEvent::Focused(false));
        assert!(!input.focused());
        assert!(!input.key_down(KeyCode::Space));
        assert!(input.key_released(KeyCode::Space));
        assert!(input.just_released(Action::Jump));
    }

    #[test]
    fn typed_text_and_events_are_per_view() {
        let mut input = Input::new();
        input.fold(WindowEvent::TextEntered { ch: u32::from('h') });
        input.fold(WindowEvent::TextEntered { ch: u32::from('i') });
        input.fold(WindowEvent::Resized {
            width: 4,
            height: 4,
        });
        assert_eq!(input.text(), "hi");
        assert_eq!(input.events().len(), 2, "window management is not input");
        input.end_frame();
        assert_eq!(input.text(), "");
        assert_eq!(input.tick_view().text(), "hi");
    }

    const PAD0: GamepadId = GamepadId(0);

    fn connect(input: &mut Input, pad: GamepadId) {
        input.fold_pad(GamepadEvent::Connected {
            pad,
            info: GamepadInfo {
                rumble: true,
                wireless: false,
            },
        });
    }

    fn press(pad: GamepadId, button: GamepadButton, pressed: bool) -> GamepadEvent {
        GamepadEvent::Button {
            pad,
            button,
            pressed,
        }
    }

    #[test]
    fn pointer_buttons_report_edges_and_the_wheel_and_pointer_accumulate() {
        let mut input = Input::new();
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
        });
        // A second press of a held button is no new edge.
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
        });
        assert!(
            input.button_down(PointerButton::Left) && input.button_pressed(PointerButton::Left)
        );
        assert!(!input.button_released(PointerButton::Left));
        input.end_frame();
        assert!(!input.button_pressed(PointerButton::Left));
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: false,
        });
        // Releasing what is not held is nothing.
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Right,
            pressed: false,
        });
        assert!(input.button_released(PointerButton::Left));
        assert!(!input.button_released(PointerButton::Right));
        assert!(!input.button_down(PointerButton::Left));
        input.fold(WindowEvent::Wheel { dx: 1.0, dy: 2.0 });
        input.fold(WindowEvent::Wheel { dx: 0.5, dy: -0.5 });
        assert_eq!(input.wheel(), [1.5, 1.5]);
        input.fold(WindowEvent::PointerMoved { x: 10.0, y: 20.0 });
        assert_eq!(input.pointer(), Some([10.0, 20.0]));
        input.end_frame();
        assert_eq!(input.wheel(), [0.0, 0.0]);
        assert_eq!(input.pointer(), Some([10.0, 20.0]));
    }

    #[test]
    fn keys_down_are_listed_in_key_order_and_a_lone_release_is_nothing() {
        let mut input = Input::new();
        assert!(!input.any_key_pressed());
        input.fold(key(KeyCode::KeyB, true));
        input.fold(key(KeyCode::KeyA, true));
        input.fold(key(KeyCode::KeyC, false));
        assert!(input.any_key_pressed());
        assert!(!input.key_released(KeyCode::KeyC));
        let down = input.frame_view().keys_down();
        assert_eq!(down, &[KeyCode::KeyA, KeyCode::KeyB]);
    }

    #[test]
    fn text_that_is_not_a_character_is_dropped() {
        let mut input = Input::new();
        input.fold(WindowEvent::TextEntered { ch: 0xD800 });
        input.fold(WindowEvent::TextEntered { ch: u32::from('z') });
        assert_eq!(input.text(), "z");
    }

    #[test]
    fn a_controller_reports_its_buttons_sticks_and_departure() {
        let mut input = Input::new();
        assert!(!input.pad_connected(PAD0) && input.first_pad().is_none());
        connect(&mut input, GamepadId(2));
        connect(&mut input, PAD0);
        assert_eq!(input.first_pad(), Some(PAD0));
        assert!(input.pad_connected(PAD0));
        input.fold_pad(press(PAD0, GamepadButton::South, true));
        input.fold_pad(press(PAD0, GamepadButton::South, true));
        assert!(input.pad_down(PAD0, GamepadButton::South));
        assert!(input.pad_pressed(PAD0, GamepadButton::South));
        input.fold_pad(GamepadEvent::Axis {
            pad: PAD0,
            axis: GamepadAxis::LeftStickX,
            value: 0.5,
        });
        input.fold_pad(GamepadEvent::Axis {
            pad: PAD0,
            axis: GamepadAxis::LeftStickY,
            value: -0.25,
        });
        input.fold_pad(GamepadEvent::Axis {
            pad: PAD0,
            axis: GamepadAxis::RightStickX,
            value: 1.0,
        });
        assert_eq!(input.pad_axis(PAD0, GamepadAxis::LeftStickX), 0.5);
        assert_eq!(input.pad_left_stick(PAD0), [0.5, -0.25]);
        assert_eq!(input.pad_right_stick(PAD0), [1.0, 0.0]);
        assert_eq!(input.frame_view().pad_events().len(), 7);
        input.end_frame();
        assert!(!input.pad_pressed(PAD0, GamepadButton::South));
        input.fold_pad(press(PAD0, GamepadButton::South, false));
        // Releasing a button that is not held is nothing.
        input.fold_pad(press(PAD0, GamepadButton::East, false));
        assert!(input.pad_released(PAD0, GamepadButton::South));
        assert!(!input.pad_released(PAD0, GamepadButton::East));
        input.fold_pad(press(PAD0, GamepadButton::North, true));
        input.fold_pad(GamepadEvent::Disconnected { pad: PAD0 });
        assert!(!input.pad_connected(PAD0));
        assert!(input.pad_released(PAD0, GamepadButton::North));
        assert!(!input.pad_down(PAD0, GamepadButton::North));
        assert_eq!(input.pad_axis(PAD0, GamepadAxis::LeftStickX), 0.0);
        // A slot beyond the tracked controllers is ignored, and a query
        // about it answers with rest.
        input.fold_pad(press(GamepadId(200), GamepadButton::South, true));
        assert!(!input.pad_down(GamepadId(200), GamepadButton::South));
    }

    #[test]
    fn events_are_replayed_to_a_consumer_in_the_order_they_arrived() {
        let mut input = Input::new();
        connect(&mut input, PAD0);
        input.fold(key(KeyCode::KeyA, true));
        input.fold_pad(press(PAD0, GamepadButton::South, true));
        input.fold(key(KeyCode::KeyA, false));
        let mut seen = Vec::new();
        input
            .frame_view()
            .for_each_event(|event| seen.push(format!("{event:?}")));
        assert_eq!(seen.len(), 4);
        assert!(seen[0].starts_with("Gamepad(Connected"), "{seen:?}");
        assert!(seen[1].contains("pressed: true"), "{seen:?}");
        assert!(seen[2].starts_with("Gamepad(Button"), "{seen:?}");
        assert!(seen[3].contains("pressed: false"), "{seen:?}");
    }

    #[test]
    fn releasing_everything_lets_go_of_keys_buttons_and_controller_state() {
        let mut input = Input::new();
        input.bind(Binding::key(KeyCode::Space), Action::Jump);
        connect(&mut input, PAD0);
        input.fold(key(KeyCode::Space, true));
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
        });
        input.fold_pad(press(PAD0, GamepadButton::South, true));
        input.end_frame();
        input.release_all();
        assert!(!input.key_down(KeyCode::Space) && input.key_released(KeyCode::Space));
        assert!(!input.button_down(PointerButton::Left));
        assert!(input.button_released(PointerButton::Left));
        assert!(input.pad_released(PAD0, GamepadButton::South));
        assert!(input.pad_connected(PAD0));
        assert!(!input.held(Action::Jump));
    }

    #[test]
    fn focus_loss_keeps_controllers_only_when_they_may_play_in_the_background() {
        for background in [false, true] {
            let mut input = Input::new();
            input.set_background_pads(background);
            assert_eq!(input.background_pads(), background);
            connect(&mut input, PAD0);
            input.fold_pad(press(PAD0, GamepadButton::South, true));
            input.fold(WindowEvent::Focused(false));
            assert_eq!(
                input.pad_down(PAD0, GamepadButton::South),
                background,
                "background pads: {background}"
            );
        }
    }

    #[test]
    fn the_tick_view_is_brought_up_to_date_with_what_changed_meanwhile() {
        let mut input = Input::new();
        connect(&mut input, PAD0);
        input.fold_frame(key(KeyCode::KeyA, true));
        input.fold_tick(key(KeyCode::KeyA, true));
        input.fold_frame(WindowEvent::Focused(false));
        input.fold_frame(key(KeyCode::KeyB, true));
        input.fold_frame(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
        });
        input.fold_tick(WindowEvent::PointerButton {
            button: PointerButton::Right,
            pressed: true,
        });
        input.fold_frame(WindowEvent::PointerMoved { x: 3.0, y: 4.0 });
        let mut out = Vec::new();
        input.tick_resync(&mut out);
        let released_a = key(KeyCode::KeyA, false);
        let pressed_b = key(KeyCode::KeyB, true);
        assert!(out.contains(&released_a), "{out:?}");
        assert!(out.contains(&pressed_b), "{out:?}");
        assert!(out.contains(&WindowEvent::Focused(false)), "{out:?}");
        assert!(out.contains(&WindowEvent::PointerButton {
            button: PointerButton::Right,
            pressed: false
        }));
        assert!(out.contains(&WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true
        }));
        assert!(out.contains(&WindowEvent::PointerMoved { x: 3.0, y: 4.0 }));
        // Releases come before presses, so the tick never holds a key
        // the frame has already let go of.
        let first_press = out.iter().position(|e| *e == pressed_b).unwrap();
        let last_release = out.iter().position(|e| *e == released_a).unwrap();
        assert!(last_release < first_press);
    }

    #[test]
    fn the_tick_side_controllers_follow_the_frame_side_ones() {
        let mut input = Input::new();
        // Slot 0 is connected on the tick side only: it left meanwhile.
        input.tick.apply_pad(GamepadEvent::Connected {
            pad: PAD0,
            info: GamepadInfo::default(),
        });
        // Slot 1 is connected on both, with a stale button and axis.
        let one = GamepadId(1);
        for view in [&mut input.frame, &mut input.tick] {
            view.apply_pad(GamepadEvent::Connected {
                pad: one,
                info: GamepadInfo::default(),
            });
        }
        input.tick.apply_pad(press(one, GamepadButton::South, true));
        input.frame.apply_pad(press(one, GamepadButton::East, true));
        input.frame.apply_pad(GamepadEvent::Axis {
            pad: one,
            axis: GamepadAxis::LeftTrigger,
            value: 0.75,
        });
        // Slot 2 is connected on the frame side only: it arrived meanwhile.
        let two = GamepadId(2);
        input.frame.apply_pad(GamepadEvent::Connected {
            pad: two,
            info: GamepadInfo::default(),
        });
        input.frame.apply_pad(press(two, GamepadButton::West, true));
        let mut out = Vec::new();
        input.tick_resync_pads(&mut out);
        assert!(
            out.contains(&GamepadEvent::Disconnected { pad: PAD0 }),
            "{out:?}"
        );
        assert!(
            out.contains(&press(one, GamepadButton::South, false)),
            "{out:?}"
        );
        assert!(
            out.contains(&press(one, GamepadButton::East, true)),
            "{out:?}"
        );
        assert!(
            out.contains(&GamepadEvent::Axis {
                pad: one,
                axis: GamepadAxis::LeftTrigger,
                value: 0.75
            }),
            "{out:?}"
        );
        assert!(
            out.contains(&GamepadEvent::Connected {
                pad: two,
                info: GamepadInfo::default()
            }),
            "{out:?}"
        );
        assert!(
            out.contains(&press(two, GamepadButton::West, true)),
            "{out:?}"
        );
        assert!(!out.iter().any(|event| event.pad() == GamepadId(3)));
    }

    #[test]
    fn injected_events_wait_to_be_taken_and_a_buffer_comes_back_only_when_idle() {
        let mut input = Input::new();
        assert!(!input.has_injected());
        input.inject(key(KeyCode::KeyA, true));
        input.inject_gamepad(press(PAD0, GamepadButton::South, true));
        assert!(input.has_injected());
        let events = input.take_injected();
        let pads = input.take_injected_pads();
        assert_eq!((events.len(), pads.len()), (1, 1));
        assert!(!input.has_injected());
        // A buffer handed back is emptied for reuse, unless events were
        // injected in the meantime.
        input.restore_injected(events.clone());
        assert_eq!(input.take_injected().len(), 0);
        input.inject(key(KeyCode::KeyB, true));
        input.restore_injected(events);
        assert_eq!(input.take_injected(), vec![key(KeyCode::KeyB, true)]);
    }

    #[test]
    fn rumble_requests_queue_and_a_stop_clears_them() {
        let mut input = Input::new();
        let request = RumbleRequest {
            pad: PAD0,
            low: 100,
            high: 200,
            duration_ms: 50,
        };
        input.rumble(request);
        assert_eq!(input.rumble, vec![request]);
        input.stop_rumble();
        assert!(input.rumble.is_empty() && input.stop_rumble);
        input.rumble(request);
        input.discard_rumble();
        assert!(input.rumble.is_empty() && !input.stop_rumble);
    }

    #[test]
    fn the_pointer_leaving_is_noticed_only_when_the_tick_side_has_not_seen_it() {
        let mut input = Input::new();
        input.fold(WindowEvent::PointerMoved { x: 1.0, y: 2.0 });
        assert!(!input.pointer_left_meanwhile());
        input.pointer_left_frame();
        assert!(input.pointer_left_meanwhile());
        input.pointer_left_tick();
        assert!(!input.pointer_left_meanwhile());
        assert_eq!(input.pointer(), None);
    }

    #[test]
    fn actions_are_configured_and_queried_per_type() {
        let mut input = Input::new();
        assert!(input.actions::<Action>().is_none());
        assert!(!input.held(Action::Jump) && !input.just_released(Action::Jump));
        input
            .configure_actions::<Action>(|map| map.bind(Binding::key(KeyCode::KeyJ), Action::Jump));
        input.fold(key(KeyCode::KeyJ, true));
        assert!(input.just_pressed(Action::Jump));
        assert!(input.actions::<Action>().is_some());
        input.begin_tick();
        assert!(input.actions::<Action>().is_some());
        input.end_tick();
        assert!(format!("{input:?}").contains("action_types"));
    }

    #[test]
    fn a_key_pressed_twice_without_a_release_is_one_press() {
        let mut input = Input::new();
        input.fold(key(KeyCode::KeyA, true));
        input.end_frame();
        input.fold(key(KeyCode::KeyA, true));
        assert!(input.key_down(KeyCode::KeyA));
        assert!(!input.key_pressed(KeyCode::KeyA), "no new edge");
    }

    #[test]
    fn what_both_views_already_agree_on_needs_no_catching_up() {
        let mut input = Input::new();
        input.fold(key(KeyCode::KeyA, true));
        input.fold(WindowEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
        });
        let mut out = Vec::new();
        input.tick_resync(&mut out);
        assert_eq!(out.len(), 0, "{out:?}");
    }

    #[test]
    fn a_second_binding_of_the_same_action_type_joins_the_first_layer() {
        let mut input = Input::new();
        input.bind(Binding::key(KeyCode::KeyA), Action::Jump);
        input.bind(Binding::key(KeyCode::KeyB), Action::Jump);
        input.configure_actions::<Action>(|_| {});
        input
            .configure_actions::<Action>(|map| map.bind(Binding::key(KeyCode::KeyC), Action::Jump));
        input.fold(key(KeyCode::KeyB, true));
        assert!(input.just_pressed(Action::Jump));
        input.fold(key(KeyCode::KeyB, false));
        input.end_frame();
        input.fold(key(KeyCode::KeyC, true));
        assert!(input.just_pressed(Action::Jump));
    }
}
