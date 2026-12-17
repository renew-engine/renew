//! Interaction: the input events an interface hears, the events it
//! emits, hit testing through clips and stacking, hover and press,
//! drag and drop, and keyboard and gamepad focus navigation.

use renew_fixed::Fixed;

use super::bind::Value;
use super::fx::{self, f};
use super::layout::Overflow;
use super::style::State;
use super::text::TextMetrics;
use super::tree::{Element, ElementId, HitMode, Interface};
use super::types::Length;
use super::widgets::WidgetKind;
use crate::Rect;

const NIL: u32 = u32::MAX;

/// How far the pointer travels, in logical pixels, before a press
/// becomes a drag.
const DRAG_THRESHOLD: i32 = 6;

/// A pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerButton {
    /// Left mouse button, or a touch.
    Primary,
    /// Right mouse button.
    Secondary,
    /// Middle mouse button.
    Middle,
}

/// The keys the interface itself gives meaning to. Text arrives as
/// [`InputEvent::Text`], never as keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Tab.
    Tab,
    /// Enter or return.
    Enter,
    /// Escape.
    Escape,
    /// Space bar.
    Space,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// The A key (select all with control).
    A,
    /// The C key (copy with control).
    C,
    /// The V key (paste with control).
    V,
    /// The X key (cut with control).
    X,
}

/// Modifier keys held with a key press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    /// Shift is held.
    pub shift: bool,
    /// Control (or command) is held.
    pub ctrl: bool,
    /// Alt is held.
    pub alt: bool,
}

/// A direction of focus navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavDir {
    /// Toward the top of the screen.
    Up,
    /// Toward the bottom.
    Down,
    /// Toward the left.
    Left,
    /// Toward the right.
    Right,
}

/// A device-independent navigation action: what a d-pad, a stick, or a
/// remapped key means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavAction {
    /// Move focus up.
    Up,
    /// Move focus down.
    Down,
    /// Move focus left.
    Left,
    /// Move focus right.
    Right,
    /// Move focus to the next element in navigation order.
    Next,
    /// Move focus to the previous element.
    Prev,
    /// Activate the focused element.
    Submit,
    /// Back out: close a popup, dismiss a modal.
    Cancel,
}

/// Which kind of device last drove the interface: what decides which
/// glyphs a prompt row should show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InputDevice {
    /// Mouse or touch.
    #[default]
    Pointer,
    /// Keyboard.
    Keyboard,
    /// Gamepad.
    Gamepad,
}

/// One input event. Pointer positions are physical pixels in the same
/// space as the viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// The pointer moved.
    PointerMoved {
        /// Physical x.
        x: i32,
        /// Physical y.
        y: i32,
    },
    /// The pointer left the surface.
    PointerLeft,
    /// Whatever was held is no longer: the window lost focus, a touch
    /// was cancelled, the device went away. Ends the pointer capture,
    /// the press, a drag in progress (with its [`Event::DragEnd`]) and
    /// every held key or direction, without activating anything.
    Cancel,
    /// A pointer button went down at the current position.
    PointerDown(PointerButton),
    /// A pointer button came up at the current position.
    PointerUp(PointerButton),
    /// The wheel turned, in lines; positive `dy` reveals content
    /// further down.
    Wheel {
        /// Horizontal lines.
        dx: Fixed,
        /// Vertical lines.
        dy: Fixed,
    },
    /// A key went down or up.
    Key {
        /// Which key.
        key: Key,
        /// Down or up.
        down: bool,
        /// Modifiers held.
        mods: Mods,
    },
    /// A character was typed.
    Text(char),
    /// The host's clipboard contents, in answer to
    /// [`Event::PasteRequested`].
    Paste(String),
    /// A navigation action from a gamepad or a remapped key went down
    /// or up. The interface repeats held directions itself.
    Nav {
        /// Which action.
        action: NavAction,
        /// Down or up.
        down: bool,
    },
}

/// One thing the interface decided, for the game to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An element was clicked or submitted.
    Click(ElementId),
    /// The secondary button was clicked on an element.
    SecondaryClick(ElementId),
    /// A widget's value changed by user input.
    Changed {
        /// The widget.
        id: ElementId,
        /// Its new value.
        value: Value,
    },
    /// Enter was pressed in a text field, or a hold button completed.
    Submit(ElementId),
    /// Focus moved.
    FocusChanged {
        /// Who had it.
        from: Option<ElementId>,
        /// Who has it now.
        to: Option<ElementId>,
    },
    /// The element under the pointer changed.
    HoverChanged {
        /// What was under it.
        from: Option<ElementId>,
        /// What is under it now.
        to: Option<ElementId>,
    },
    /// A drag began.
    DragStart {
        /// The dragged element.
        id: ElementId,
        /// The payload it was given.
        payload: u64,
    },
    /// A drag moved onto or off a drop target.
    DragOver {
        /// The dragged element.
        source: ElementId,
        /// The target under the pointer, if any.
        target: Option<ElementId>,
    },
    /// A drag was released on a drop target.
    Drop {
        /// The dragged element.
        source: ElementId,
        /// Where it landed.
        target: ElementId,
        /// The payload it carried.
        payload: u64,
    },
    /// A drag ended, on a target or not.
    DragEnd(ElementId),
    /// A virtual list wants `element` filled with the content of row
    /// or cell `index`.
    BindItem {
        /// The list.
        list: ElementId,
        /// The recycled row element.
        element: ElementId,
        /// Which item it now shows.
        index: u32,
    },
    /// Cancel was pressed while this modal was on top.
    ModalDismissed(ElementId),
    /// Cancel was pressed with nothing to close.
    Cancel,
    /// A toast's time ran out and it was removed.
    ToastExpired(ElementId),
    /// Text was copied: the host should put it on the clipboard.
    Copy(String),
    /// A text field wants the clipboard: answer with
    /// [`InputEvent::Paste`].
    PasteRequested(ElementId),
    /// A scroll view's offset changed.
    Scrolled(ElementId),
    /// A window's close button was clicked.
    Closed(ElementId),
    /// The kind of device driving the interface changed.
    DeviceChanged(InputDevice),
}

/// What the pointer is doing between a press and its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capture {
    None,
    Slider(ElementId),
    ScrollDrag {
        id: ElementId,
        /// Where the pointer was pressed.
        press: (Fixed, Fixed),
        /// The view's scroll offset at the press.
        start: (Fixed, Fixed),
        moved: bool,
    },
    ScrollThumb {
        id: ElementId,
        vertical: bool,
        grab: Fixed,
    },
    TextSelect(ElementId),
    WindowMove {
        id: ElementId,
        /// Where the pointer was pressed.
        press: (Fixed, Fixed),
        /// The window's layout offset and box at the press.
        start_offset: crate::Edges,
        start_rect: Rect,
    },
}

/// A drag in progress, or a press that may become one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DragState {
    pub source: ElementId,
    pub payload: u64,
    pub origin: (Fixed, Fixed),
    pub active: bool,
    pub over: Option<ElementId>,
}

/// What is being repeated while held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repeated {
    Nav(NavAction),
    Key(Key, Mods),
}

/// A held key or direction and the time until it fires again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Repeat {
    pub what: Repeated,
    pub timer: Fixed,
}

/// The tooltip's target, its delay timer, and its plate once shown.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TooltipState {
    pub target: Option<ElementId>,
    pub timer: Fixed,
    pub shown: Option<ElementId>,
    /// Whether the tooltip follows focus (keys, gamepad) rather than
    /// the pointer: whichever moved last.
    pub by_keys: bool,
}

impl Interface {
    // ----- hit testing ------------------------------------------------

    /// The topmost element at a point in logical pixels, honouring
    /// stacking order, clipping, scrolling and hit modes.
    #[must_use]
    pub fn hit_test(&self, x: Fixed, y: Fixed) -> Option<ElementId> {
        self.hit(0, x, y, (Fixed::ZERO, Fixed::ZERO), 0)
            .map(|index| self.id_at(index))
    }

    fn hittable(el: &Element) -> bool {
        match el.hit {
            HitMode::Pass => false,
            HitMode::Block => true,
            HitMode::Auto => {
                el.kind != WidgetKind::None
                    || el.focusable
                    || el.shown.background.is_visible()
                    || el.tooltip.is_some()
                    || el.drag_payload.is_some()
                    || el.drop_target
            }
        }
    }

    fn hit(
        &self,
        index: u32,
        x: Fixed,
        y: Fixed,
        offset: (Fixed, Fixed),
        depth: u32,
    ) -> Option<u32> {
        let el = &self.els[index as usize];
        if !el.shown_at_all() || depth > super::layout::MAX_DEPTH {
            return None;
        }
        let offset = (offset.0 + el.shift.0, offset.1 + el.shift.1);
        let rect = el.rect.translated(offset.0, offset.1);
        let inside = rect.contains_point(x, y);
        if el.c_layout.overflow == Overflow::Clip && !inside {
            return None;
        }
        let inner = (offset.0 - el.scroll.0, offset.1 - el.scroll.1);
        // Topmost first: the highest z-index, and within one z-index the
        // latest sibling. One pass per distinct z, from the top down.
        let mut ceiling = i32::from(i16::MAX) + 1;
        loop {
            let mut layer: Option<i32> = None;
            for child in &el.children {
                let z = i32::from(self.els[child.index as usize].c_layout.z_index);
                if z < ceiling && layer.is_none_or(|best| z > best) {
                    layer = Some(z);
                }
            }
            let Some(layer) = layer else {
                break;
            };
            for child in el.children.iter().rev() {
                if i32::from(self.els[child.index as usize].c_layout.z_index) == layer
                    && let Some(found) = self.hit(child.index, x, y, inner, depth + 1)
                {
                    return Some(found);
                }
            }
            ceiling = layer;
        }
        (inside && Self::hittable(el)).then_some(index)
    }

    /// The nearest element at or above `index` that reacts to a press.
    fn press_target(&self, index: u32) -> Option<u32> {
        let mut at = index;
        loop {
            let el = &self.els[at as usize];
            if el.kind.is_interactive() || el.focusable || el.drag_payload.is_some() {
                return self.is_enabled(self.id_at(at)).then_some(at);
            }
            if el.parent == NIL {
                return None;
            }
            at = el.parent;
        }
    }

    pub(crate) fn ancestor_where(
        &self,
        index: u32,
        test: impl Fn(&Element) -> bool,
    ) -> Option<u32> {
        let mut at = index;
        loop {
            let el = &self.els[at as usize];
            if test(el) {
                return Some(at);
            }
            if el.parent == NIL {
                return None;
            }
            at = el.parent;
        }
    }

    pub(crate) fn is_within(&self, index: u32, ancestor: u32) -> bool {
        let mut at = index;
        loop {
            if at == ancestor {
                return true;
            }
            at = self.els[at as usize].parent;
            if at == NIL {
                return false;
            }
        }
    }

    /// The element currently under the pointer.
    #[must_use]
    pub fn hovered(&self) -> Option<ElementId> {
        self.hover_chain
            .first()
            .copied()
            .filter(|id| self.is_live(*id))
    }

    /// The element currently held down.
    #[must_use]
    pub fn pressed(&self) -> Option<ElementId> {
        self.pressed.filter(|id| self.is_live(*id))
    }

    /// The device kind that last drove the interface.
    #[must_use]
    pub fn last_device(&self) -> InputDevice {
        self.last_device
    }

    /// Tell the interface which device drives it before (or besides)
    /// its input: a console or pad-first game says
    /// [`InputDevice::Gamepad`] at start. Prompt glyphs follow it,
    /// [`Event::DeviceChanged`] is emitted when it changes, and the focus
    /// ring is shown for keys and pads and hidden for the pointer.
    pub fn set_input_device(&mut self, device: InputDevice) {
        self.note_device(device);
        self.set_focus_visible(device != InputDevice::Pointer);
    }

    fn note_device(&mut self, device: InputDevice) {
        if self.last_device != device {
            self.last_device = device;
            self.refresh_prompts();
            self.emit(Event::DeviceChanged(device));
        }
    }

    /// Recompute what is under the pointer and move the `HOVER` state.
    pub(crate) fn refresh_hover(&mut self) {
        let hit = if self.pointer_seen {
            self.hit(
                0,
                self.pointer.0,
                self.pointer.1,
                (Fixed::ZERO, Fixed::ZERO),
                0,
            )
        } else {
            None
        };
        let old_top = self
            .hover_chain
            .first()
            .copied()
            .filter(|id| self.is_live(*id));
        let new_top = hit.map(|index| self.id_at(index));
        if old_top == new_top && self.hover_chain.iter().all(|id| self.is_live(*id)) {
            return;
        }
        let mut chain = core::mem::take(&mut self.hover_chain);
        for id in chain.drain(..) {
            if let Some(index) = self.idx(id) {
                self.set_state_at(index, State::HOVER, false);
            }
        }
        let mut at = hit;
        while let Some(index) = at {
            chain.push(self.id_at(index));
            self.set_state_at(index, State::HOVER, true);
            let parent = self.els[index as usize].parent;
            at = (parent != NIL).then_some(parent);
        }
        self.hover_chain = chain;
        self.emit(Event::HoverChanged {
            from: old_top,
            to: new_top,
        });
    }

    // ----- events in --------------------------------------------------

    /// Feed one input event.
    pub fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::PointerMoved { x, y } => {
                self.pointer = (self.to_logical(f(x)), self.to_logical(f(y)));
                self.pointer_seen = true;
                self.on_pointer_move();
            }
            InputEvent::PointerLeft => {
                // A pointer that is gone holds nothing: whatever it had
                // pressed, captured or was dragging ends here, with no
                // activation.
                self.pointer_seen = false;
                self.cancel_pointer();
                self.refresh_hover();
            }
            InputEvent::Cancel => self.cancel_input(),
            InputEvent::PointerDown(PointerButton::Primary) => {
                self.note_device(InputDevice::Pointer);
                self.on_press();
            }
            InputEvent::PointerUp(PointerButton::Primary) => self.on_release(),
            InputEvent::PointerUp(PointerButton::Secondary) => {
                if let Some(id) = self.hovered() {
                    self.emit(Event::SecondaryClick(id));
                }
            }
            InputEvent::PointerDown(_) | InputEvent::PointerUp(_) => {}
            InputEvent::Wheel { dx, dy } => self.on_wheel(dx, dy),
            InputEvent::Key { key, down, mods } => {
                if matches!(key, Key::Enter | Key::Space) {
                    self.submit_held = down;
                }
                if down {
                    self.note_device(InputDevice::Keyboard);
                    self.on_key(key, mods);
                    if matches!(
                        key,
                        Key::Left
                            | Key::Right
                            | Key::Up
                            | Key::Down
                            | Key::Backspace
                            | Key::Delete
                            | Key::Tab
                    ) {
                        self.repeat = Some(Repeat {
                            what: Repeated::Key(key, mods),
                            timer: self.repeat_delay,
                        });
                    }
                } else if matches!(self.repeat, Some(Repeat { what: Repeated::Key(held, _), .. }) if held == key)
                {
                    self.repeat = None;
                }
            }
            InputEvent::Text(ch) => {
                self.note_device(InputDevice::Keyboard);
                self.text_typed(ch);
            }
            InputEvent::Paste(text) => self.text_pasted(&text),
            InputEvent::Nav { action, down } => {
                if action == NavAction::Submit {
                    self.submit_held = down;
                }
                if down {
                    self.note_device(InputDevice::Gamepad);
                    self.on_nav(action);
                    if matches!(
                        action,
                        NavAction::Up | NavAction::Down | NavAction::Left | NavAction::Right
                    ) {
                        self.repeat = Some(Repeat {
                            what: Repeated::Nav(action),
                            timer: self.repeat_delay,
                        });
                    }
                } else if matches!(self.repeat, Some(Repeat { what: Repeated::Nav(held), .. }) if held == action)
                {
                    self.repeat = None;
                }
            }
        }
    }

    /// Set the key and direction repeat timing, in seconds.
    pub fn set_key_repeat(&mut self, delay: Fixed, interval: Fixed) {
        self.repeat_delay = delay.max(Fixed::ZERO);
        self.repeat_interval = interval.max(fx::ratio(1, 100));
    }

    /// Timers that run on the frame: key repeat and the tooltip delay.
    pub(crate) fn tick_input(&mut self, dt: Fixed) {
        if let Some(mut repeat) = self.repeat {
            repeat.timer -= dt;
            let mut fired = 0;
            while repeat.timer <= Fixed::ZERO && fired < 4 {
                repeat.timer += self.repeat_interval;
                fired += 1;
                match repeat.what {
                    Repeated::Nav(action) => self.on_nav(action),
                    Repeated::Key(key, mods) => self.on_key(key, mods),
                }
            }
            if self.repeat.is_some() {
                self.repeat = Some(repeat);
            }
        }
        self.tick_tooltip(dt);
    }

    fn on_pointer_move(&mut self) {
        self.tooltip.by_keys = false;
        let (x, y) = self.pointer;
        match self.capture {
            Capture::None => {}
            Capture::Slider(id) => self.slider_drag(id),
            Capture::TextSelect(id) => self.text_pointer(id, true),
            Capture::WindowMove {
                id,
                press,
                start_offset,
                start_rect,
            } => self.window_drag(id, press, start_offset, start_rect),
            Capture::ScrollThumb { id, vertical, grab } => {
                self.scroll_thumb_drag(id, vertical, grab);
            }
            Capture::ScrollDrag {
                id,
                press,
                start,
                moved,
            } => {
                // Always measured from the press: however many moves
                // arrive between two layouts, the content sits where the
                // pointer has carried it, to the fraction of a pixel.
                let delta = (x - press.0, y - press.1);
                let far = delta.0.abs() > f(DRAG_THRESHOLD) || delta.1.abs() > f(DRAG_THRESHOLD);
                if moved || far {
                    if !moved {
                        // The press is now a scroll, not a click.
                        self.release_pressed();
                        self.capture = Capture::ScrollDrag {
                            id,
                            press,
                            start,
                            moved: true,
                        };
                    }
                    self.scroll_by_drag(id, (start.0 - delta.0, start.1 - delta.1));
                }
            }
        }
        if let Some(mut drag) = self.drag {
            if !drag.active {
                let far = (x - drag.origin.0).abs() > f(DRAG_THRESHOLD)
                    || (y - drag.origin.1).abs() > f(DRAG_THRESHOLD);
                if far {
                    drag.active = true;
                    self.release_pressed();
                    if let Some(index) = self.idx(drag.source) {
                        self.set_state_at(index, State::DRAGGING, true);
                    }
                    self.emit(Event::DragStart {
                        id: drag.source,
                        payload: drag.payload,
                    });
                }
            }
            if drag.active {
                let source = self.idx(drag.source);
                let target = self
                    .hit(0, x, y, (Fixed::ZERO, Fixed::ZERO), 0)
                    .and_then(|index| self.ancestor_where(index, |el| el.drop_target))
                    .filter(|index| Some(*index) != source)
                    .map(|index| self.id_at(index));
                if target != drag.over {
                    if let Some(index) = drag.over.and_then(|id| self.idx(id)) {
                        self.set_state_at(index, State::DROP_HOVER, false);
                    }
                    if let Some(index) = target.and_then(|id| self.idx(id)) {
                        self.set_state_at(index, State::DROP_HOVER, true);
                    }
                    drag.over = target;
                    self.emit(Event::DragOver {
                        source: drag.source,
                        target,
                    });
                }
            }
            self.drag = Some(drag);
        }
        self.refresh_hover();
    }

    fn release_pressed(&mut self) {
        if let Some(index) = self.pressed.take().and_then(|id| self.idx(id)) {
            self.set_state_at(index, State::PRESSED, false);
        }
    }

    fn on_press(&mut self) {
        self.refresh_hover();
        self.set_focus_visible(false);
        self.hide_tooltip();
        let (x, y) = self.pointer;
        let hit = self.hit(0, x, y, (Fixed::ZERO, Fixed::ZERO), 0);
        self.popup_press(hit);
        let Some(hit) = hit else {
            self.set_focus(None);
            return;
        };
        // A scroll bar under the pointer takes the press before anything
        // inside the view does.
        if self.scroll_bar_press(hit) {
            return;
        }
        let target = self.press_target(hit);
        self.release_pressed();
        if let Some(target) = target {
            let id = self.id_at(target);
            self.pressed = Some(id);
            self.set_state_at(target, State::PRESSED, true);
            // Focus goes to the pressed element, or to the widget it is
            // part of: pressing a selector's arrow focuses the selector.
            let holder = self
                .ancestor_where(target, |el| el.focusable)
                .map(|index| self.id_at(index));
            self.set_focus(holder);
            if let Some(payload) = self.els[target as usize].drag_payload {
                self.drag = Some(DragState {
                    source: id,
                    payload,
                    origin: (x, y),
                    active: false,
                    over: None,
                });
            }
            self.widget_press(target);
        } else {
            self.set_focus(None);
        }
        // Dragging the content of a scroll view scrolls it, unless
        // something more specific already took the pointer.
        if self.capture == Capture::None
            && self.drag.is_none()
            && let Some(scroller) = self.ancestor_where(hit, |el| el.kind == WidgetKind::ScrollView)
        {
            let id = self.id_at(scroller);
            self.capture = Capture::ScrollDrag {
                id,
                press: (x, y),
                start: self.els[scroller as usize].scroll,
                moved: false,
            };
        }
        // A finger put down on coasting content stops it.
        self.stop_coasting(hit);
    }

    /// End everything the pointer holds — capture, press, drag — without
    /// activating anything. A drag in progress ends with its
    /// [`Event::DragEnd`].
    pub(crate) fn cancel_pointer(&mut self) {
        let capture = core::mem::replace(&mut self.capture, Capture::None);
        if let Capture::ScrollDrag { id, .. } = capture {
            self.scroll_release(id, true);
        }
        self.release_pressed();
        if let Some(drag) = self.drag.take()
            && drag.active
        {
            self.end_drag(&drag, false);
        }
    }

    /// End everything that is held: what [`InputEvent::Cancel`] does.
    /// The pointer's capture, press and drag end without activating
    /// anything, and held keys and directions stop repeating.
    pub fn cancel_input(&mut self) {
        self.cancel_pointer();
        self.repeat = None;
        self.submit_held = false;
        self.refresh_hover();
    }

    /// Clear a finished drag's states and emit its events. A drop is
    /// reported only when asked for and both ends are still live; the
    /// end of the drag only when its source is.
    fn end_drag(&mut self, drag: &DragState, drop: bool) {
        if let Some(index) = self.idx(drag.source) {
            self.set_state_at(index, State::DRAGGING, false);
        }
        let source_live = self.is_live(drag.source);
        if let Some(target) = drag.over
            && let Some(index) = self.idx(target)
        {
            self.set_state_at(index, State::DROP_HOVER, false);
            if drop && source_live {
                self.record(7, target, drag.payload);
                self.emit(Event::Drop {
                    source: drag.source,
                    target,
                    payload: drag.payload,
                });
            }
        }
        if source_live {
            self.emit(Event::DragEnd(drag.source));
        }
    }

    fn on_release(&mut self) {
        let (x, y) = self.pointer;
        let capture = core::mem::replace(&mut self.capture, Capture::None);
        let scrolled = matches!(capture, Capture::ScrollDrag { moved: true, .. });
        if let Capture::ScrollDrag { id, moved, .. } = capture {
            self.scroll_release(id, !moved);
        }
        let drag = self.drag.take();
        let pressed = self.pressed;
        self.release_pressed();
        if let Some(drag) = drag
            && drag.active
        {
            self.end_drag(&drag, true);
            self.refresh_hover();
            return;
        }
        if scrolled {
            self.refresh_hover();
            return;
        }
        let Some(pressed) = pressed else {
            return;
        };
        let over = self
            .hit(0, x, y, (Fixed::ZERO, Fixed::ZERO), 0)
            .and_then(|index| self.press_target(index))
            .map(|index| self.id_at(index));
        if over == Some(pressed) {
            self.activate(pressed);
        }
        self.refresh_hover();
    }

    fn on_wheel(&mut self, dx: Fixed, dy: Fixed) {
        let Some(top) = self.hovered().and_then(|id| self.idx(id)) else {
            return;
        };
        self.wheel_scroll(top, dx, dy);
    }

    fn on_key(&mut self, key: Key, mods: Mods) {
        self.validate_held();
        self.set_focus_visible(true);
        if self.text_key(key, mods) {
            return;
        }
        let action = match key {
            Key::Left => NavAction::Left,
            Key::Right => NavAction::Right,
            Key::Up => NavAction::Up,
            Key::Down => NavAction::Down,
            Key::Tab if mods.shift => NavAction::Prev,
            Key::Tab => NavAction::Next,
            Key::Enter | Key::Space => NavAction::Submit,
            Key::Escape => NavAction::Cancel,
            Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                self.page_scroll(key);
                return;
            }
            _ => return,
        };
        self.on_nav(action);
    }

    fn on_nav(&mut self, action: NavAction) {
        self.validate_held();
        self.set_focus_visible(true);
        self.tooltip.by_keys = true;
        self.hide_tooltip();
        if self.widget_nav(action) {
            return;
        }
        match action {
            NavAction::Up => {
                self.navigate(NavDir::Up);
            }
            NavAction::Down => {
                self.navigate(NavDir::Down);
            }
            NavAction::Left => {
                self.navigate(NavDir::Left);
            }
            NavAction::Right => {
                self.navigate(NavDir::Right);
            }
            NavAction::Next => self.focus_step(false),
            NavAction::Prev => self.focus_step(true),
            NavAction::Submit => {
                if let Some(focus) = self.focus() {
                    self.activate(focus);
                }
            }
            NavAction::Cancel => self.cancel(),
        }
    }

    // ----- focus ------------------------------------------------------

    /// The element holding keyboard and gamepad focus.
    #[must_use]
    pub fn focus(&self) -> Option<ElementId> {
        self.focus.filter(|id| self.is_live(*id))
    }

    /// Whether the focus ring shows: at start (before any pointer
    /// press), after a key or pad press, or as last set by
    /// [`Self::set_focus_visible`].
    #[must_use]
    pub fn focus_visible(&self) -> bool {
        self.focus_visible
    }

    /// Move focus, or clear it. The newly focused element is scrolled
    /// into view inside every scroll view that holds it.
    pub fn set_focus(&mut self, id: Option<ElementId>) {
        let id = id.filter(|id| self.is_live(*id));
        let old = self.focus();
        if old == id {
            return;
        }
        if let Some(index) = old.and_then(|id| self.idx(id)) {
            self.set_state_at(index, State::FOCUSED, false);
        }
        self.focus = id;
        if let Some(index) = old.and_then(|id| self.idx(id)) {
            self.set_state_at(index, State::FOCUS_RING, false);
        }
        if let Some(index) = id.and_then(|id| self.idx(id)) {
            self.set_state_at(index, State::FOCUSED, true);
            self.set_state_at(index, State::FOCUS_RING, self.focus_visible);
            self.reveal(index);
            // An element focused before it was ever laid out has no
            // place to scroll to yet: do it again after the next solve.
            let rect = self.els[index as usize].rect;
            self.reveal_pending = rect.width <= Fixed::ZERO || rect.height <= Fixed::ZERO;
            self.record(1, self.id_at(index), 0);
        }
        self.text_focus_changed(old, id);
        self.emit(Event::FocusChanged { from: old, to: id });
    }

    /// Show or hide the focus ring ([`State::FOCUS_RING`]) on whatever
    /// has focus, now and for focus moved later, until input says
    /// otherwise: a key or pad press shows it, a pointer press hides it.
    ///
    /// The ring starts shown, so focus the game sets on its first screen
    /// ([`Self::focus_first_in`], [`Self::set_focus`]) is visible before
    /// any input arrives. A pointer-first game that wants no ring until
    /// a key is pressed calls this with `false` (or
    /// [`Self::set_input_device`] with [`InputDevice::Pointer`]).
    pub fn set_focus_visible(&mut self, visible: bool) {
        if self.focus_visible != visible {
            self.focus_visible = visible;
            if let Some(index) = self.focus().and_then(|id| self.idx(id)) {
                self.set_state_at(index, State::FOCUS_RING, visible);
            }
        }
    }

    /// Whether the element can take focus.
    pub fn set_focusable(&mut self, id: ElementId, focusable: bool) {
        if let Some(el) = self.el_mut(id) {
            el.focusable = focusable;
        }
    }

    /// Link `id` to a neighbour explicitly: navigation in `dir` goes
    /// to `to` instead of to the nearest element.
    pub fn set_nav_link(&mut self, id: ElementId, dir: NavDir, to: Option<ElementId>) {
        if let Some(el) = self.el_mut(id) {
            el.nav[dir as usize] = to;
        }
    }

    /// Make `id` a focus scope. While focus is inside a trapping scope,
    /// navigation never leaves it.
    pub fn set_focus_scope(&mut self, id: ElementId, trap: bool) {
        if let Some(el) = self.el_mut(id) {
            el.scope = Some(trap);
        }
    }

    /// Place the element in navigation order: lower values come first,
    /// ties keep document order. The default is zero.
    pub fn set_nav_order(&mut self, id: ElementId, order: i16) {
        if let Some(el) = self.el_mut(id) {
            el.nav_order = order;
        }
    }

    /// The subtree navigation is confined to right now: the top modal,
    /// else the nearest trapping scope around the focus, else
    /// everything.
    fn scope_root(&self) -> u32 {
        if let Some(popup) = self.open_popup() {
            return popup;
        }
        if let Some(index) = self.focus().and_then(|id| self.idx(id))
            && let Some(scope) = self.ancestor_where(index, |el| el.scope == Some(true))
        {
            return scope;
        }
        if let Some(index) = self.modals.last().and_then(|modal| self.idx(modal.panel)) {
            return index;
        }
        0
    }

    fn collect_focusable(&self, index: u32, enabled: bool, out: &mut Vec<u32>, depth: u32) {
        let el = &self.els[index as usize];
        if !el.shown_at_all() || depth > super::layout::MAX_DEPTH {
            return;
        }
        let enabled = enabled && el.enabled;
        if el.focusable && enabled {
            out.push(index);
        }
        for child in &el.children {
            self.collect_focusable(child.index, enabled, out, depth + 1);
        }
    }

    /// Whether the element and every ancestor is shown and enabled: the
    /// condition for holding focus or a press, and for being activated.
    pub(crate) fn reachable(&self, index: u32) -> bool {
        let mut at = index;
        loop {
            let el = &self.els[at as usize];
            if !el.shown_at_all() || !el.enabled {
                return false;
            }
            if el.parent == NIL {
                return true;
            }
            at = el.parent;
        }
    }

    /// The first focusable element at or under `index`, in document
    /// order, skipping whatever is hidden or disabled.
    pub(crate) fn first_focusable(&self, index: u32, depth: u32) -> Option<u32> {
        let el = &self.els[index as usize];
        if !el.shown_at_all() || !el.enabled || depth > super::layout::MAX_DEPTH {
            return None;
        }
        if el.focusable {
            return Some(index);
        }
        el.children
            .iter()
            .find_map(|child| self.first_focusable(child.index, depth + 1))
    }

    /// Take focus, the press and a drag away from elements that can no
    /// longer hold them: hidden, disabled or removed since.
    ///
    /// Focus moves to the focusable element nearest to where it was —
    /// the rule navigation uses after the focused element is removed —
    /// looking first under the nearest ancestor that is still shown and
    /// enabled and widening outwards, always inside an open modal or
    /// popup; it is cleared when nothing can take it.
    pub(crate) fn validate_held(&mut self) {
        if let Some(index) = self.focus().and_then(|id| self.idx(id))
            && !self.reachable(index)
        {
            let own = self.screen_rect(index);
            let place = if own.width > Fixed::ZERO || own.height > Fixed::ZERO {
                own
            } else {
                self.last_focus_rect.unwrap_or(own)
            };
            let candidates = self.take_candidates();
            let (px, py) = place.center();
            let nearest = |ui: &Self, within: Option<u32>| {
                candidates
                    .iter()
                    .copied()
                    .filter(|candidate| within.is_none_or(|at| ui.is_within(*candidate, at)))
                    .min_by_key(|candidate| {
                        let (cx, cy) = ui.screen_rect(*candidate).center();
                        (cx - px).abs() + (cy - py).abs()
                    })
            };
            let mut target = None;
            let mut at = self.els[index as usize].parent;
            while at != NIL && target.is_none() {
                if self.reachable(at) {
                    target = nearest(self, Some(at));
                }
                at = self.els[at as usize].parent;
            }
            let target = target
                .or_else(|| nearest(self, None))
                .map(|target| self.id_at(target));
            self.scratch_indices = candidates;
            self.set_focus(target);
        }
        let press_lost = self
            .pressed
            .is_some_and(|id| self.idx(id).is_none_or(|index| !self.reachable(index)));
        let drag_lost = self.drag.is_some_and(|drag| !self.is_live(drag.source));
        if press_lost || drag_lost {
            self.cancel_pointer();
        }
    }

    /// Work that waits for rectangles: scrolling a newly focused element
    /// into view, remembering where focus is, and showing what was held
    /// back for a frame.
    pub(crate) fn after_layout(&mut self) {
        let focus = self.focus().and_then(|id| self.idx(id));
        if let Some(index) = focus {
            if core::mem::take(&mut self.reveal_pending) {
                self.reveal(index);
            }
            self.last_focus_rect = Some(self.screen_rect(index));
        }
        if !self.settling.is_empty() {
            let mut settling = core::mem::take(&mut self.settling);
            settling.retain(|id| {
                let Some(el) = self.el_mut(*id) else {
                    return false;
                };
                el.settle = el.settle.saturating_sub(1);
                el.settle > 0
            });
            self.settling = settling;
        }
    }

    /// Keep an open dropdown's list on its face. When the face moves —
    /// its row's text changed, the page scrolled a little, its own open
    /// style padded it — the list moves (and takes its width) with it.
    /// The list closes only when the face is removed, hidden, disabled,
    /// or scrolled wholly out of a view that clips it.
    pub(crate) fn follow_dropdown(&mut self, metrics: &dyn TextMetrics) {
        let Some((owner, popup)) = self.open_dropdown else {
            return;
        };
        if owner == popup {
            return;
        }
        let face = self.idx(owner).filter(|face| self.reachable(*face));
        let (Some(face), Some(list)) = (face, self.idx(popup)) else {
            self.close_dropdown();
            return;
        };
        let now = self.screen_rect(face);
        if !self.in_view(face, now) {
            self.close_dropdown();
            return;
        }
        let then = self.dropdown_anchor;
        if now == then {
            return;
        }
        self.dropdown_anchor = now;
        let el = &mut self.els[list as usize];
        // Opened upwards, the list hangs from the face's top edge;
        // otherwise from its bottom edge.
        let up = el.rect.y < then.y;
        let dx = now.x - then.x;
        let dy = if up {
            now.y - then.y
        } else {
            now.bottom() - then.bottom()
        };
        let width = Length::Px(now.width);
        // The list's own placement is the kit's, not a style rule's:
        // patch the resolved layout too, unless a rule overrides it, so
        // no restyle (and no size transition) is needed.
        let (offset, old_width) = (el.layout.offset, el.layout.width);
        el.layout.offset.left += dx;
        el.layout.offset.top += dy;
        el.layout.width = width;
        if el.c_layout.offset == offset {
            el.c_layout.offset = el.layout.offset;
        }
        if el.c_layout.width == old_width {
            el.c_layout.width = width;
        }
        if let Some(layer) = self.idx(self.popup_layer) {
            self.rearrange(layer, metrics);
        }
    }

    /// Whether any of `rect` (the element at `index` on screen) is left
    /// inside every scroll view and clipping box above it.
    fn in_view(&self, index: u32, rect: Rect) -> bool {
        let mut at = self.els[index as usize].parent;
        while at != NIL {
            let el = &self.els[at as usize];
            if el.kind == WidgetKind::ScrollView || el.c_layout.overflow == Overflow::Clip {
                let clip = self.screen_rect(at);
                let seen = rect.intersection(&clip);
                if seen.width <= Fixed::ZERO || seen.height <= Fixed::ZERO {
                    return false;
                }
            }
            at = el.parent;
        }
        true
    }

    /// Hold an element back from drawing until it has been laid out
    /// with its content: for this update and the next.
    pub(crate) fn hold_back(&mut self, id: ElementId) {
        if let Some(el) = self.el_mut(id) {
            if el.settle == 0 {
                self.settling.push(id);
            }
            if let Some(el) = self.el_mut(id) {
                el.settle = 2;
            }
        }
    }

    /// The focusable elements of the active scope, in navigation order,
    /// in the reusable list: give it back to `scratch_indices`.
    fn take_candidates(&mut self) -> Vec<u32> {
        let root = self.scope_root();
        let mut out = core::mem::take(&mut self.scratch_indices);
        out.clear();
        let enabled = self.is_enabled(self.id_at(root));
        self.collect_focusable(root, enabled, &mut out, 0);
        if out
            .iter()
            .any(|index| self.els[*index as usize].nav_order != 0)
        {
            out.sort_by_key(|index| self.els[*index as usize].nav_order);
        }
        out
    }

    /// Every element focus can reach right now, in navigation order:
    /// document order, reordered by [`Self::set_nav_order`], confined
    /// to the active focus scope.
    #[must_use]
    pub fn navigation_order(&self) -> Vec<ElementId> {
        let root = self.scope_root();
        let mut out = Vec::new();
        let enabled = self.is_enabled(self.id_at(root));
        self.collect_focusable(root, enabled, &mut out, 0);
        if out
            .iter()
            .any(|index| self.els[*index as usize].nav_order != 0)
        {
            out.sort_by_key(|index| self.els[*index as usize].nav_order);
        }
        out.into_iter().map(|index| self.id_at(index)).collect()
    }

    fn focus_step(&mut self, backwards: bool) {
        let order = self.take_candidates();
        if !order.is_empty() {
            let current = self.focus().and_then(|id| self.idx(id));
            let at =
                current.and_then(|index| order.iter().position(|candidate| *candidate == index));
            let next = match (at, backwards) {
                (None, false) => 0,
                (None, true) => order.len() - 1,
                (Some(at), false) => (at + 1) % order.len(),
                (Some(at), true) => (at + order.len() - 1) % order.len(),
            };
            let id = self.id_at(order[next]);
            self.set_focus(Some(id));
        }
        self.scratch_indices = order;
    }

    pub(crate) fn screen_rect(&self, index: u32) -> Rect {
        let (dx, dy) = self.displacement(index);
        self.els[index as usize].rect.translated(dx, dy)
    }

    /// Move focus in a direction: by an explicit link when the focused
    /// element has one that can take focus now, else to the nearest
    /// focusable element that way. Answers whether focus moved.
    ///
    /// "Nearest" means: an element that overlaps the current one across
    /// the direction of travel always wins over one that does not; among
    /// those, the closest along the direction. With nothing in line, an
    /// element off to the side is taken only when it lies more along
    /// the direction than across it (inside a 45 degree cone), sideways
    /// distance counting four times.
    ///
    /// An explicit link is followed only to an element that is shown,
    /// enabled and inside the active scope; otherwise the search above
    /// decides. With nothing focused, the press focuses the element
    /// nearest to where focus last was — so losing the focused element
    /// does not send the player back to the top — and failing that the
    /// first element in order.
    pub fn navigate(&mut self, dir: NavDir) -> bool {
        let candidates = self.take_candidates();
        let moved = self.navigate_among(dir, &candidates);
        self.scratch_indices = candidates;
        moved
    }

    fn navigate_among(&mut self, dir: NavDir, candidates: &[u32]) -> bool {
        let current = self.focus().and_then(|id| self.idx(id));
        if let Some(current) = current
            && let Some(link) = self.els[current as usize].nav[dir as usize]
            && let Some(target) = self.idx(link)
            && candidates.contains(&target)
        {
            self.set_focus(Some(link));
            return true;
        }
        let Some(current_index) = current else {
            // Nothing is focused: the press brings focus back to the
            // element nearest to where it last was, or failing that to
            // the first in order. Directions count from there on.
            let target = match self.last_focus_rect {
                Some(last) => {
                    let (lx, ly) = last.center();
                    candidates.iter().copied().min_by_key(|candidate| {
                        let (cx, cy) = self.screen_rect(*candidate).center();
                        (cx - lx).abs() + (cy - ly).abs()
                    })
                }
                None => candidates.first().copied(),
            }
            .map(|index| self.id_at(index));
            self.set_focus(target);
            return target.is_some();
        };
        let from = self.screen_rect(current_index);
        let (fcx, fcy) = from.center();
        // Work in a frame where travel is along +x.
        let frame = |rect: Rect| -> (Fixed, Fixed, Fixed, Fixed) {
            // (near edge along, far edge along, low cross, high cross)
            match dir {
                NavDir::Right => (rect.x, rect.right(), rect.y, rect.bottom()),
                NavDir::Left => (-rect.right(), -rect.x, rect.y, rect.bottom()),
                NavDir::Down => (rect.y, rect.bottom(), rect.x, rect.right()),
                NavDir::Up => (-rect.bottom(), -rect.y, rect.x, rect.right()),
            }
        };
        let (_, from_far, from_low, from_high) = frame(from);
        let from_mid = match dir {
            NavDir::Right => fcx,
            NavDir::Left => -fcx,
            NavDir::Down => fcy,
            NavDir::Up => -fcy,
        };
        let from_cross_mid = (from_low + from_high) / f(2);
        let mut best: Option<((bool, Fixed), u32)> = None;
        for &candidate in candidates {
            if Some(candidate) == current {
                continue;
            }
            let (near, far, low, high) = frame(self.screen_rect(candidate));
            let mid = (near + far) / f(2);
            if mid <= from_mid {
                continue;
            }
            let along = (near - from_far).max(Fixed::ZERO);
            let sideways = (low - from_high).max(from_low - high).max(Fixed::ZERO);
            // Out of the beam, only what lies more ahead than aside.
            if sideways > Fixed::ZERO && along < sideways {
                continue;
            }
            let off_centre = ((low + high) / f(2) - from_cross_mid).abs();
            // Anything in the beam — overlapping the current element
            // across the direction of travel — beats anything outside it.
            let score = (
                sideways > Fixed::ZERO,
                along + sideways * f(4) + off_centre / f(16),
            );
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, candidate));
            }
        }
        if let Some((_, target)) = best {
            let id = self.id_at(target);
            self.set_focus(Some(id));
            true
        } else {
            false
        }
    }

    /// Scroll every scroll view above `index` so that it is in view.
    pub(crate) fn reveal(&mut self, index: u32) {
        let mut child = index;
        loop {
            let parent = self.els[child as usize].parent;
            if parent == NIL {
                return;
            }
            if self.els[parent as usize].kind == WidgetKind::ScrollView {
                let view = self.els[parent as usize]
                    .rect
                    .inset(self.els[parent as usize].c_layout.padding);
                // The target's place in the view's unscrolled content.
                let mut rect = self.els[index as usize].rect;
                let mut at = index;
                while self.els[at as usize].parent != parent {
                    at = self.els[at as usize].parent;
                    if at == NIL {
                        break;
                    }
                    let el = &self.els[at as usize];
                    rect = rect.translated(el.shift.0 - el.scroll.0, el.shift.1 - el.scroll.1);
                }
                let scroll = self.els[parent as usize].scroll;
                let mut next = scroll;
                if rect.y - scroll.1 < view.y {
                    next.1 = rect.y - view.y;
                } else if rect.bottom() - scroll.1 > view.bottom() {
                    next.1 = rect.bottom() - view.bottom();
                }
                if rect.x - scroll.0 < view.x {
                    next.0 = rect.x - view.x;
                } else if rect.right() - scroll.0 > view.right() {
                    next.0 = rect.right() - view.right();
                }
                if next != scroll {
                    let id = self.id_at(parent);
                    self.scroll_to(id, next.0, next.1);
                }
            }
            child = parent;
        }
    }

    // ----- drag and drop ----------------------------------------------

    /// Make the element draggable, carrying `payload`; `None` stops it.
    pub fn set_draggable(&mut self, id: ElementId, payload: Option<u64>) {
        if let Some(el) = self.el_mut(id) {
            el.drag_payload = payload;
        }
    }

    /// Whether drags may be dropped on the element.
    pub fn set_drop_target(&mut self, id: ElementId, accepts: bool) {
        if let Some(el) = self.el_mut(id) {
            el.drop_target = accepts;
        }
    }

    /// The drag in progress: the dragged element, its payload, and how
    /// far the pointer has carried it in logical pixels.
    #[must_use]
    pub fn dragging(&self) -> Option<(ElementId, u64, (Fixed, Fixed))> {
        self.drag.filter(|drag| drag.active).map(|drag| {
            (
                drag.source,
                drag.payload,
                (
                    self.pointer.0 - drag.origin.0,
                    self.pointer.1 - drag.origin.1,
                ),
            )
        })
    }

    /// The pointer position in logical pixels.
    #[must_use]
    pub fn pointer(&self) -> (Fixed, Fixed) {
        self.pointer
    }
}
