//! The built-in widgets: builders that assemble them from plain
//! elements and classes, and the behaviour behind each.
//!
//! A widget is nothing a game could not build itself: a few elements,
//! some classes a theme styles, a behaviour tag on the root. Every
//! builder returns the widget's root element; its parts are ordinary
//! children that can be restyled or given more content.

use renew_fixed::Fixed;

use super::bind::Value;
use super::fx::{self, f};
use super::input::{Capture, Event, InputDevice, Key, Mods, NavAction};
use super::layout::{AlignItems, Anchors, Axis, Justify, Layout, Overflow, Position};
use super::style::{Animation, AnimationId, Keyframe, Prop, State, class};
use super::text::{Shaper, TextMetrics};
use super::tree::{ElementId, HitMode, Interface, ModalEntry, WorldAnchor};
use super::types::{Image, Length};
use crate::{Edges, Rect};

const NIL: u32 = u32::MAX;
/// Logical pixels one wheel line scrolls.
const WHEEL_STEP: i32 = 48;
/// The most columns a virtual grid lays out.
const MAX_VIRTUAL_COLUMNS: u32 = 256;
/// The most rows and cells a virtual list keeps as elements at once.
const MAX_REALISED: u32 = 4096;

/// What kind of widget an element is, for hit testing, focus and
/// queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    /// A plain element.
    #[default]
    None,
    /// Text.
    Label,
    /// A picture.
    Image,
    /// A push button.
    Button,
    /// A button that must be held to fire.
    HoldButton,
    /// A switch or checkbox.
    Toggle,
    /// One choice of a group.
    Radio,
    /// A draggable value.
    Slider,
    /// A read-only bar.
    Progress,
    /// A scrolling viewport (also a virtual list).
    ScrollView,
    /// A tab container.
    Tabs,
    /// One tab header.
    Tab,
    /// A dropdown's face.
    Dropdown,
    /// A selector that steps through options with arrows.
    Selector,
    /// One arrow of a selector.
    SelectorArrow,
    /// One option of an open dropdown.
    DropdownItem,
    /// A text field.
    TextInput,
    /// A movable window.
    Window,
    /// A window's title bar.
    WindowTitle,
    /// A window's close button.
    WindowClose,
    /// A tree.
    Tree,
    /// A tree row.
    TreeItem,
    /// A recycled row or cell of a virtual list.
    ListItem,
    /// A discrete meter.
    Pips,
    /// A modal dialog's plate.
    Modal,
    /// A toast.
    Toast,
    /// A tooltip plate.
    Tooltip,
}

impl WidgetKind {
    /// Whether a press on the element is the widget's to handle.
    #[must_use]
    pub const fn is_interactive(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::HoldButton
                | Self::Toggle
                | Self::Radio
                | Self::Slider
                | Self::Tab
                | Self::Dropdown
                | Self::Selector
                | Self::SelectorArrow
                | Self::DropdownItem
                | Self::TextInput
                | Self::WindowTitle
                | Self::WindowClose
                | Self::TreeItem
                | Self::ListItem
        )
    }
}

/// A scroll view's motion state.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScrollState {
    /// Logical pixels per second the content is coasting at.
    pub velocity: (Fixed, Fixed),
    /// The offset at the last tick while dragged: the velocity estimate
    /// is how far the content moved between two ticks.
    pub drag_from: (Fixed, Fixed),
    pub dragging: bool,
    /// The chosen item of a virtual list.
    pub selected: Option<u32>,
    /// A virtual item to focus once it is realised.
    pub pending_focus: Option<u32>,
    /// Rebind every realised slot on the next update.
    pub refresh: bool,
    /// The item range and count the slots were last realised for, so a
    /// frame in which nothing scrolled does no work at all.
    pub realised: Option<(u32, u32, u32)>,
}

/// A text field's editing state.
#[derive(Clone, Debug, Default)]
pub(crate) struct TextInputState {
    /// Caret position, bytes into the text.
    pub caret: u32,
    /// The other end of the selection; equal to the caret when none.
    pub anchor: u32,
    /// How far the text is scrolled left, logical pixels.
    pub scroll: Fixed,
    /// The most characters the field accepts; zero is no limit.
    pub max_chars: u32,
    pub placeholder: String,
    /// Caret and anchor x in text space, measured on update.
    pub caret_x: Fixed,
    pub anchor_x: Fixed,
    /// A press waiting for metrics: its x in text space. It places the
    /// caret and the anchor.
    pub pending_press: Option<Fixed>,
    /// The latest drag position waiting for metrics, in text space. It
    /// moves the caret only, after any press of the same frame.
    pub pending_drag: Option<Fixed>,
    /// Seconds since the caret last moved, for its blink.
    pub blink: Fixed,
}

/// A dropdown's options and choice.
#[derive(Clone, Debug, Default)]
pub(crate) struct DropdownState {
    pub options: Vec<String>,
    pub selected: u32,
    pub label: Option<ElementId>,
}

/// The behaviour and state behind a widget's root element.
#[derive(Clone, Debug, Default)]
pub(crate) enum Widget {
    #[default]
    None,
    Hold {
        duration: Fixed,
        held: Fixed,
        fill: ElementId,
    },
    Toggle {
        checked: bool,
    },
    Radio {
        group: u32,
        checked: bool,
    },
    Slider {
        min: Fixed,
        max: Fixed,
        step: Fixed,
        value: Fixed,
        rail: ElementId,
        fill: ElementId,
        thumb: ElementId,
    },
    Progress {
        value: Fixed,
        fill: ElementId,
    },
    Pips {
        filled: u32,
    },
    Scroll(Box<ScrollState>),
    Tabs {
        selected: u32,
        bar: ElementId,
        body: ElementId,
    },
    TabHeader {
        tabs: ElementId,
        index: u32,
        page: ElementId,
    },
    Dropdown(Box<DropdownState>),
    Selector(Box<DropdownState>),
    SelectorArrow {
        owner: ElementId,
        forward: bool,
    },
    DropdownItem {
        owner: ElementId,
        index: u32,
    },
    TextInput(Box<TextInputState>),
    Window {
        body: ElementId,
    },
    WindowTitle {
        window: ElementId,
    },
    WindowClose {
        window: ElementId,
    },
    Tree {
        selected: Option<ElementId>,
    },
    TreeItem {
        tree: ElementId,
        body: ElementId,
        arrow: ElementId,
        expanded: bool,
    },
    ListItem {
        list: ElementId,
    },
}

/// How scroll bar thumbs are drawn and how wide a lane they take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbarStyle {
    /// Thumb thickness, logical pixels.
    pub thickness: Fixed,
    /// Distance between the thumb and the view's edges.
    pub inset: Fixed,
    /// The shortest a thumb gets, however long the content.
    pub min_length: Fixed,
    /// Corner radius of the thumb.
    pub radius: Fixed,
    /// Thumb colour.
    pub color: super::types::Color,
}

/// One entry of a prompt row: the glyph for each kind of device, and
/// the verb beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prompt<'a> {
    /// The key cap shown for keyboard and mouse: `"E"`, `"Esc"`.
    pub key: &'a str,
    /// The glyph shown for a gamepad: `"A"`, `"LB"`.
    pub pad: &'a str,
    /// What the input does: `"Open"`.
    pub label: &'a str,
}

impl Interface {
    // ----- builders ---------------------------------------------------

    fn part(&mut self, parent: ElementId, class: &str) -> ElementId {
        let id = self.add_with(parent, class);
        if let Some(el) = self.el_mut(id) {
            el.part = true;
            el.hit = HitMode::Pass;
        }
        id
    }

    fn make(
        &mut self,
        parent: ElementId,
        class: &str,
        kind: WidgetKind,
        widget: Widget,
    ) -> ElementId {
        let id = self.add_with(parent, class);
        if let Some(el) = self.el_mut(id) {
            el.kind = kind;
            el.widget = widget;
            el.focusable = kind.is_interactive() && kind != WidgetKind::WindowTitle;
        }
        id
    }

    /// A line or block of text. Accepts inline markup.
    pub fn label(&mut self, parent: ElementId, text: &str) -> ElementId {
        let id = self.add_with(parent, class::LABEL);
        self.set_text(id, text);
        if let Some(el) = self.el_mut(id) {
            el.kind = WidgetKind::Label;
            el.hit = HitMode::Pass;
        }
        id
    }

    /// A label whose text comes from a localisation key.
    pub fn label_key(&mut self, parent: ElementId, key: &str) -> ElementId {
        let id = self.label(parent, "");
        self.set_text_key(id, key);
        id
    }

    /// A picture at its natural size unless the layout says otherwise.
    pub fn image(&mut self, parent: ElementId, image: Image) -> ElementId {
        let id = self.add(parent);
        if let Some(el) = self.el_mut(id) {
            el.kind = WidgetKind::Image;
            el.image = Some(image);
            el.hit = HitMode::Pass;
        }
        id
    }

    /// A raised surface laying its children out in a column.
    pub fn panel(&mut self, parent: ElementId) -> ElementId {
        let id = self.add_with(parent, class::PANEL);
        if let Some(el) = self.el_mut(id) {
            el.layout = Layout::column();
        }
        id
    }

    /// An empty element that takes all the leftover room in its parent's
    /// flex line, pushing what follows to the far end.
    pub fn spacer(&mut self, parent: ElementId) -> ElementId {
        let id = self.add_layout(parent, Layout::default().growing(1));
        self.set_hit_mode(id, HitMode::Pass);
        id
    }

    /// Open a popup menu with its top-left at a point in logical
    /// pixels (kept on screen): a context menu. Choosing an entry emits
    /// [`Event::Changed`] on the returned element with the entry's index
    /// as an `Int`, and closes the menu; so does a press outside it or
    /// Cancel, without the event. Navigation is trapped inside while it
    /// is open.
    pub fn popup_menu(&mut self, x: Fixed, y: Fixed, options: &[&str]) -> ElementId {
        self.close_dropdown();
        let layer = self.popup_layer;
        let origin = self
            .rect(layer)
            .map_or((Fixed::ZERO, Fixed::ZERO), |layer| (layer.x, layer.y));
        let popup = self.scroll_view(layer);
        self.add_class(popup, class::DROPDOWN_POPUP);
        let row_height = self.tokens.control_height * f(4) / f(5);
        let (screen_width, screen_height) = self.logical_size();
        let width = f(220);
        let height = (row_height * f(i32::try_from(options.len()).unwrap_or(0)) + f(8))
            .min(screen_height - f(16));
        let left = x.min(screen_width - width - f(8)).max(f(8));
        let top = y.min(screen_height - height - f(8)).max(f(8));
        if let Some(el) = self.el_mut(popup) {
            el.layout = Layout {
                position: Position::Absolute,
                anchors: Anchors::TOP_LEFT,
                offset: Edges {
                    left: left - origin.0,
                    top: top - origin.1,
                    ..Edges::ZERO
                },
                min_width: Length::Px(width),
                max_height: Length::Px(height),
                overflow: Overflow::Clip,
                ..Layout::column()
            };
            el.scope = Some(true);
        }
        let mut first = None;
        for (at, option) in options.iter().enumerate() {
            let item = self.make(
                popup,
                class::DROPDOWN_ITEM,
                WidgetKind::DropdownItem,
                Widget::DropdownItem {
                    owner: popup,
                    index: u32::try_from(at).unwrap_or(0),
                },
            );
            self.label_plain(item, option);
            first.get_or_insert(item);
        }
        self.menu_return = self.focus();
        self.open_dropdown = Some((popup, popup));
        if self.last_device != InputDevice::Pointer {
            self.set_focus_visible(true);
            self.set_focus(first);
        }
        popup
    }

    /// Select the next or previous tab of a tab container, wrapping at
    /// the ends: what a shoulder button does. Emits [`Event::Changed`].
    pub fn cycle_tab(&mut self, tabs: ElementId, forward: bool) {
        let Some(&Widget::Tabs { selected, bar, .. }) = self.el(tabs).map(|el| &el.widget) else {
            return;
        };
        let count = u32::try_from(self.children(bar).len()).unwrap_or(0);
        if count < 2 {
            return;
        }
        let next = if forward {
            (selected + 1) % count
        } else {
            (selected + count - 1) % count
        };
        self.set_selected(tabs, next);
        self.changed(tabs, Value::Int(i64::from(next)));
    }

    /// A thin dividing line across the parent.
    pub fn separator(&mut self, parent: ElementId) -> ElementId {
        self.add_with(parent, class::SEPARATOR)
    }

    /// A push button. Emits [`Event::Click`].
    pub fn button(&mut self, parent: ElementId, text: &str) -> ElementId {
        let id = self.make(parent, class::BUTTON, WidgetKind::Button, Widget::None);
        self.label(id, text);
        id
    }

    /// A button that fires only after being held for `seconds`, filling
    /// as it goes. Emits [`Event::Submit`].
    pub fn hold_button(&mut self, parent: ElementId, text: &str, seconds: Fixed) -> ElementId {
        let id = self.make(parent, class::BUTTON, WidgetKind::HoldButton, Widget::None);
        let fill = self.part(id, class::PROGRESS_FILL);
        if let Some(el) = self.el_mut(fill) {
            el.layout = Layout {
                anchors: Anchors {
                    min: (Fixed::ZERO, Fixed::ZERO),
                    max: (Fixed::ZERO, Fixed::ONE),
                },
                ..Layout::absolute(Anchors::STRETCH)
            };
            el.look.opacity = fx::ratio(1, 2);
        }
        self.label(id, text);
        if let Some(el) = self.el_mut(id) {
            el.widget = Widget::Hold {
                duration: seconds.max(fx::ratio(1, 20)),
                held: Fixed::ZERO,
                fill,
            };
            el.layout.overflow = Overflow::Clip;
        }
        self.holds.push(id);
        id
    }

    /// A switch with a label. Emits [`Event::Changed`] with a `Bool`.
    pub fn toggle(&mut self, parent: ElementId, text: &str, checked: bool) -> ElementId {
        let id = self.make(
            parent,
            class::TOGGLE,
            WidgetKind::Toggle,
            Widget::Toggle { checked },
        );
        let track = self.part(id, class::TOGGLE_TRACK);
        if let Some(el) = self.el_mut(track) {
            el.layout.align = AlignItems::Center;
        }
        self.part(track, class::TOGGLE_KNOB);
        self.caption(id, text);
        self.set_state(id, State::CHECKED, checked);
        id
    }

    /// A checkbox with a label. Emits [`Event::Changed`] with a `Bool`.
    pub fn checkbox(&mut self, parent: ElementId, text: &str, checked: bool) -> ElementId {
        let id = self.make(
            parent,
            class::TOGGLE,
            WidgetKind::Toggle,
            Widget::Toggle { checked },
        );
        let frame = self.part(id, class::CHECK_BOX);
        self.part(frame, class::CHECK_MARK);
        self.caption(id, text);
        self.set_state(id, State::CHECKED, checked);
        id
    }

    /// A control's caption; with no text, the control is its mark alone
    /// and ends flush with whatever it is lined up against.
    fn caption(&mut self, id: ElementId, text: &str) {
        if text.is_empty() {
            self.add_class(id, class::TOGGLE_BARE);
        } else {
            self.label(id, text);
        }
    }

    /// A line or block of text shown exactly as given: nothing in it is
    /// markup. For text that comes from players or data.
    pub fn label_plain(&mut self, parent: ElementId, text: &str) -> ElementId {
        let id = self.label(parent, "");
        self.set_plain_text(id, text);
        id
    }

    /// Set how long the pointer rests, or focus sits, on an element
    /// before its tooltip shows, in seconds. The default is half a
    /// second.
    pub fn set_tooltip_delay(&mut self, seconds: Fixed) {
        self.tooltip_delay = seconds.max(Fixed::ZERO);
    }

    /// One choice among the radios sharing `group`. Choosing it clears
    /// the others and emits [`Event::Changed`] with `Bool(true)`.
    pub fn radio(&mut self, parent: ElementId, text: &str, group: u32, checked: bool) -> ElementId {
        let id = self.make(
            parent,
            class::RADIO,
            WidgetKind::Radio,
            Widget::Radio { group, checked },
        );
        let ring = self.part(id, class::RADIO_RING);
        self.part(ring, class::RADIO_DOT);
        self.label(id, text);
        self.set_state(id, State::CHECKED, checked);
        id
    }

    /// One segment of a segmented control: a radio that looks like a
    /// button.
    pub fn segment(
        &mut self,
        parent: ElementId,
        text: &str,
        group: u32,
        checked: bool,
    ) -> ElementId {
        let id = self.make(
            parent,
            class::SEGMENT,
            WidgetKind::Radio,
            Widget::Radio { group, checked },
        );
        self.label(id, text);
        self.set_state(id, State::CHECKED, checked);
        id
    }

    /// The checked radio of `group`, if any.
    #[must_use]
    pub fn radio_selected(&self, group: u32) -> Option<ElementId> {
        (0..self.els.len()).find_map(|index| {
            let el = &self.els[index];
            match el.widget {
                Widget::Radio {
                    group: own,
                    checked: true,
                } if el.live && own == group => Some(self.id_at(u32::try_from(index).unwrap_or(0))),
                _ => None,
            }
        })
    }

    /// A horizontal slider over `[min, max]`. Emits [`Event::Changed`]
    /// with a `Number` while dragged or stepped.
    pub fn slider(&mut self, parent: ElementId, min: Fixed, max: Fixed, value: Fixed) -> ElementId {
        let id = self.make(parent, class::SLIDER, WidgetKind::Slider, Widget::None);
        let rail = self.add(id);
        if let Some(el) = self.el_mut(rail) {
            el.layout.grow = Fixed::ONE;
            el.hit = HitMode::Pass;
            el.part = true;
        }
        let track = self.part(rail, class::SLIDER_TRACK);
        let fill = self.part(rail, class::SLIDER_FILL);
        let thumb = self.part(rail, class::SLIDER_THUMB);
        for part in [track, fill] {
            if let Some(el) = self.el_mut(part) {
                el.layout = Layout::absolute(Anchors::MIDDLE_STRETCH_H);
            }
        }
        if let Some(el) = self.el_mut(thumb) {
            el.layout = Layout::absolute(Anchors::LEFT);
            el.layout.pivot = (fx::ratio(1, 2), fx::ratio(1, 2));
        }
        if let Some(el) = self.el_mut(id) {
            el.layout.padding = Edges::symmetric(f(10), Fixed::ZERO);
            el.widget = Widget::Slider {
                min,
                max: max.max(min),
                step: Fixed::ZERO,
                value: min,
                rail,
                fill,
                thumb,
            };
        }
        self.set_value(id, value);
        id
    }

    /// Snap a slider to multiples of `step` above its minimum; zero is
    /// continuous. Keyboard and gamepad steps use it too (a twentieth
    /// of the range when continuous).
    pub fn set_slider_step(&mut self, id: ElementId, step: Fixed) {
        if let Some(el) = self.el_mut(id)
            && let Widget::Slider { step: own, .. } = &mut el.widget
        {
            *own = step.max(Fixed::ZERO);
        }
    }

    /// A progress bar showing `value` in `[0, 1]`.
    pub fn progress(&mut self, parent: ElementId, value: Fixed) -> ElementId {
        let id = self.make(parent, class::PROGRESS, WidgetKind::Progress, Widget::None);
        let fill = self.part(id, class::PROGRESS_FILL);
        if let Some(el) = self.el_mut(id) {
            el.widget = Widget::Progress {
                value: Fixed::ZERO,
                fill,
            };
            el.layout.overflow = Overflow::Clip;
        }
        if let Some(layout) = self.layout_mut(fill) {
            layout.width = Length::Percent(Fixed::ZERO);
        }
        self.set_value(id, value);
        id
    }

    /// A discrete meter: `total` pips, the first `filled` lit.
    pub fn pips(&mut self, parent: ElementId, filled: u32, total: u32) -> ElementId {
        let id = self.make(parent, "pips", WidgetKind::Pips, Widget::Pips { filled: 0 });
        if let Some(el) = self.el_mut(id) {
            el.layout.gap = f(4);
            el.layout.align = AlignItems::Center;
            el.hit = HitMode::Pass;
        }
        for _ in 0..total.min(64) {
            let pip = self.add_with(id, class::PIP);
            self.set_hit_mode(pip, HitMode::Pass);
        }
        self.set_value(id, f(i32::try_from(filled).unwrap_or(0)));
        id
    }

    /// A scrolling viewport: content taller or wider than the box is
    /// clipped and scrolls by wheel, drag (with inertia), scroll bars
    /// and focus. Children are laid out as a column by default.
    pub fn scroll_view(&mut self, parent: ElementId) -> ElementId {
        let id = self.make(
            parent,
            class::SCROLL,
            WidgetKind::ScrollView,
            Widget::Scroll(Box::default()),
        );
        if let Some(el) = self.el_mut(id) {
            el.layout = Layout {
                overflow: Overflow::Clip,
                ..Layout::column()
            };
            el.hit = HitMode::Block;
        }
        self.scrollers.push(id);
        id
    }

    /// A virtualised list (`columns == 1`) or grid of `count` items of
    /// one height. Only the visible rows exist as elements; they are
    /// recycled as the view scrolls, and each time one is given a new
    /// item the list emits [`Event::BindItem`] for the game to fill it.
    ///
    /// `columns` is clamped to 1..=256, and at most 4096 rows and cells
    /// are realised at once however large the view and small the items:
    /// the work a list does never follows from the numbers it is given.
    pub fn virtual_list(
        &mut self,
        parent: ElementId,
        count: u32,
        item_height: Fixed,
        columns: u32,
    ) -> ElementId {
        let id = self.scroll_view(parent);
        if let Some(el) = self.el_mut(id) {
            el.virtual_content = Some((
                columns.clamp(1, MAX_VIRTUAL_COLUMNS),
                None,
                item_height.max(Fixed::ONE),
                Fixed::ZERO,
            ));
            el.virtual_count = count;
        }
        id
    }

    /// Set the gap between a virtual list's items and, for a grid, a
    /// fixed cell width (`None` shares the view's width).
    pub fn set_virtual_cells(&mut self, id: ElementId, gap: Fixed, cell_width: Option<Fixed>) {
        if let Some(el) = self.el_mut(id)
            && let Some(content) = &mut el.virtual_content
        {
            content.1 = cell_width;
            content.3 = gap.max(Fixed::ZERO);
            self.layout_dirty = true;
        }
    }

    /// Change how many items a virtual list has, and rebind what is on
    /// screen.
    pub fn set_virtual_count(&mut self, id: ElementId, count: u32) {
        if let Some(el) = self.el_mut(id) {
            el.virtual_count = count;
            if let Widget::Scroll(state) = &mut el.widget {
                state.refresh = true;
            }
            self.layout_dirty = true;
        }
    }

    /// Ask a virtual list to emit [`Event::BindItem`] again for every
    /// row on screen: the data behind it changed. Rows keep their items,
    /// stay drawn and keep focus; calling this every frame is fine.
    pub fn refresh_virtual(&mut self, id: ElementId) {
        if let Some(el) = self.el_mut(id)
            && let Widget::Scroll(state) = &mut el.widget
        {
            state.refresh = true;
        }
    }

    /// The item a recycled row currently shows.
    #[must_use]
    pub fn item_index(&self, row: ElementId) -> Option<u32> {
        self.el(row)?.virtual_index
    }

    /// A tab container: a bar of headers over the selected page.
    pub fn tabs(&mut self, parent: ElementId) -> ElementId {
        let id = self.make(parent, class::TABS, WidgetKind::Tabs, Widget::None);
        let bar = self.add_with(id, class::TAB_BAR);
        let body = self.add(id);
        if let Some(el) = self.el_mut(body) {
            el.layout = Layout::column().growing(1);
        }
        if let Some(el) = self.el_mut(id) {
            el.layout = Layout::column();
            el.widget = Widget::Tabs {
                selected: 0,
                bar,
                body,
            };
        }
        id
    }

    /// Add a tab to a tab container. Returns its page: the element to
    /// put the tab's content in. The first tab added is selected.
    pub fn tab(&mut self, tabs: ElementId, title: &str) -> ElementId {
        let Some(&Widget::Tabs { bar, body, .. }) = self.el(tabs).map(|el| &el.widget) else {
            return self.add(tabs);
        };
        let index = u32::try_from(self.children(bar).len()).unwrap_or(0);
        let page = self.add_with(body, class::TAB_PAGE);
        if let Some(el) = self.el_mut(page) {
            el.layout = Layout::column().growing(1);
            el.visible = index == 0;
        }
        let header = self.make(
            bar,
            class::TAB,
            WidgetKind::Tab,
            Widget::TabHeader { tabs, index, page },
        );
        self.label(header, title);
        let indicator = self.part(header, class::TAB_INDICATOR);
        if let Some(el) = self.el_mut(indicator) {
            el.layout = Layout::absolute(Anchors::BOTTOM_STRETCH);
        }
        self.set_state(header, State::SELECTED, index == 0);
        page
    }

    /// A dropdown showing one of `options`. Emits [`Event::Changed`]
    /// with the chosen index as an `Int`.
    pub fn dropdown(&mut self, parent: ElementId, options: &[&str], selected: u32) -> ElementId {
        let id = self.make(parent, class::DROPDOWN, WidgetKind::Dropdown, Widget::None);
        let label = self.label_plain(id, options.get(selected as usize).copied().unwrap_or(""));
        let arrow = self.label(id, "v");
        self.add_class(arrow, class::DROPDOWN_ARROW);
        if let Some(el) = self.el_mut(id) {
            el.widget = Widget::Dropdown(Box::new(DropdownState {
                options: options.iter().map(|option| (*option).to_owned()).collect(),
                selected,
                label: Some(label),
            }));
        }
        id
    }

    /// A selector: one of `options` shown between two arrows that step
    /// through them, wrapping at the ends. Left and right step it when
    /// it is focused, which makes it the natural choice control for a
    /// gamepad. Emits [`Event::Changed`] with the index as an `Int`.
    pub fn selector(&mut self, parent: ElementId, options: &[&str], selected: u32) -> ElementId {
        let id = self.make(parent, class::DROPDOWN, WidgetKind::Selector, Widget::None);
        let back = self.make(
            id,
            class::DROPDOWN_ARROW,
            WidgetKind::SelectorArrow,
            Widget::SelectorArrow {
                owner: id,
                forward: false,
            },
        );
        self.label(back, "<");
        let label = self.label_plain(id, options.get(selected as usize).copied().unwrap_or(""));
        if let Some(layout) = self.layout_mut(label) {
            layout.grow = Fixed::ONE;
        }
        self.set_prop(label, Prop::TextAlign(super::TextAlign::Center));
        let forward = self.make(
            id,
            class::DROPDOWN_ARROW,
            WidgetKind::SelectorArrow,
            Widget::SelectorArrow {
                owner: id,
                forward: true,
            },
        );
        self.label(forward, ">");
        for arrow in [back, forward] {
            // The arrows are pressed with the pointer; focus stays on
            // the selector as a whole.
            self.set_focusable(arrow, false);
            if let Some(layout) = self.layout_mut(arrow) {
                layout.padding = Edges::symmetric(f(8), Fixed::ZERO);
            }
        }
        if let Some(el) = self.el_mut(id) {
            el.widget = Widget::Selector(Box::new(DropdownState {
                options: options.iter().map(|option| (*option).to_owned()).collect(),
                selected,
                label: Some(label),
            }));
        }
        id
    }

    /// Step a selector forward or back one option, wrapping, and emit
    /// [`Event::Changed`].
    pub fn step_selector(&mut self, id: ElementId, forward: bool) {
        let Some(Widget::Selector(state)) = self.el(id).map(|el| &el.widget) else {
            return;
        };
        let count = u32::try_from(state.options.len()).unwrap_or(0);
        if count < 2 {
            return;
        }
        let next = if forward {
            (state.selected + 1) % count
        } else {
            (state.selected + count - 1) % count
        };
        self.set_selected(id, next);
        self.changed(id, Value::Int(i64::from(next)));
    }

    /// Move focus to the first focusable element inside `id` (or `id`
    /// itself): what a screen does when it opens under a gamepad.
    /// Answers whether anything took focus.
    pub fn focus_first_in(&mut self, id: ElementId) -> bool {
        let Some(root) = self.idx(id) else {
            return false;
        };
        if !self.reachable(root) {
            return false;
        }
        let Some(first) = self.first_focusable(root, 0) else {
            return false;
        };
        let target = self.id_at(first);
        self.set_focus(Some(target));
        true
    }

    /// Scroll a view by an amount in logical pixels, clamped to its
    /// content: what a right stick or a held key does each frame.
    pub fn scroll_by(&mut self, id: ElementId, dx: Fixed, dy: Fixed) {
        let (x, y) = self.scroll_offset(id);
        self.scroll_to(id, x + dx, y + dy);
    }

    /// A one-line text field. Emits [`Event::Changed`] with `Text` on
    /// every edit and [`Event::Submit`] on enter.
    pub fn text_input(&mut self, parent: ElementId, placeholder: &str) -> ElementId {
        let id = self.make(
            parent,
            class::TEXT_INPUT,
            WidgetKind::TextInput,
            Widget::TextInput(Box::new(TextInputState {
                placeholder: placeholder.to_owned(),
                ..TextInputState::default()
            })),
        );
        self.set_plain_text(id, "");
        if let Some(el) = self.el_mut(id) {
            el.layout.overflow = Overflow::Clip;
        }
        id
    }

    /// Limit a text field to `max_chars` characters; zero is no limit.
    pub fn set_input_limit(&mut self, id: ElementId, max_chars: u32) {
        if let Some(el) = self.el_mut(id)
            && let Widget::TextInput(state) = &mut el.widget
        {
            state.max_chars = max_chars;
        }
    }

    /// The contents of a text field.
    #[must_use]
    pub fn input_text(&self, id: ElementId) -> &str {
        self.text(id).unwrap_or("")
    }

    /// Replace the contents of a text field, caret at the end.
    pub fn set_input_text(&mut self, id: ElementId, text: &str) {
        self.set_plain_text(id, text);
        let end = u32::try_from(text.len()).unwrap_or(u32::MAX);
        if let Some(el) = self.el_mut(id)
            && let Widget::TextInput(state) = &mut el.widget
        {
            state.caret = end;
            state.anchor = end;
        }
    }

    /// The selected range of a text field, in bytes.
    #[must_use]
    pub fn input_selection(&self, id: ElementId) -> Option<core::ops::Range<u32>> {
        match &self.el(id)?.widget {
            Widget::TextInput(state) => {
                Some(state.caret.min(state.anchor)..state.caret.max(state.anchor))
            }
            _ => None,
        }
    }

    /// Give the element a tooltip, shown after the pointer rests on it
    /// or it is focused by keys; `None` removes it.
    pub fn set_tooltip(&mut self, id: ElementId, text: Option<&str>) {
        if let Some(el) = self.el_mut(id) {
            el.tooltip = text.map(str::to_owned);
        }
    }

    /// Open a modal dialog on top of everything: a dimmed backdrop that
    /// blocks input to what is behind, and a centred plate, which is
    /// returned for content. Focus is trapped inside until it closes.
    pub fn open_modal(&mut self) -> ElementId {
        self.close_dropdown();
        let layer = self.modal_layer;
        let backdrop = self.add_with(layer, class::MODAL_BACKDROP);
        if let Some(el) = self.el_mut(backdrop) {
            el.layout = Layout {
                ignore_safe_area: true,
                justify: Justify::Center,
                align: AlignItems::Center,
                ..Layout::absolute(Anchors::STRETCH)
            };
            el.hit = HitMode::Block;
        }
        let panel = self.add_with(backdrop, class::MODAL);
        if let Some(el) = self.el_mut(panel) {
            el.layout = Layout::column();
            el.kind = WidgetKind::Modal;
            el.scope = Some(true);
            el.hit = HitMode::Block;
        }
        let previous_focus = self.focus();
        self.modals.push(ModalEntry {
            backdrop,
            panel,
            previous_focus,
        });
        self.set_focus(None);
        panel
    }

    /// Close a modal by its plate, and every modal opened above it.
    /// Focus returns to where it was when the modal opened.
    pub fn close_modal(&mut self, panel: ElementId) {
        let Some(at) = self.modals.iter().position(|modal| modal.panel == panel) else {
            return;
        };
        let restore = self.modals[at].previous_focus;
        for modal in self.modals.split_off(at) {
            self.remove(modal.backdrop);
        }
        self.set_focus(restore.filter(|id| self.is_live(*id)));
    }

    /// The plate of the top modal, if any is open.
    #[must_use]
    pub fn top_modal(&self) -> Option<ElementId> {
        self.modals.last().map(|modal| modal.panel)
    }

    /// Show a toast for `seconds`. It fades in, stacks with other
    /// toasts in the top-right corner, and removes itself, emitting
    /// [`Event::ToastExpired`].
    pub fn toast(&mut self, text: &str, seconds: Fixed) -> ElementId {
        let layer = self.toast_layer;
        let id = self.add_with(layer, class::TOAST);
        if let Some(el) = self.el_mut(id) {
            el.kind = WidgetKind::Toast;
        }
        self.label(id, text);
        let enter = self.toast_animation();
        self.play(id, enter);
        self.toasts.push((id, seconds.max(fx::ratio(1, 4))));
        id
    }

    /// The element toasts stack in: a column over the whole safe area,
    /// packed into the top-right corner by default. Change its layout to
    /// move the stack.
    #[must_use]
    pub fn toast_layer(&self) -> ElementId {
        self.toast_layer
    }

    fn toast_animation(&mut self) -> AnimationId {
        let wanted = Animation::between(
            fx::ratio(1, 4),
            &[
                Prop::Opacity(Fixed::ZERO),
                Prop::Translate(f(24), Fixed::ZERO),
            ],
            &[
                Prop::Opacity(Fixed::ONE),
                Prop::Translate(Fixed::ZERO, Fixed::ZERO),
            ],
        )
        .eased(super::Easing::OutCubic);
        if let Some(at) = self
            .animations
            .iter()
            .position(|animation| *animation == wanted)
        {
            return AnimationId(u32::try_from(at).unwrap_or(0));
        }
        self.add_animation(wanted)
    }

    /// A window: a titled plate the player can drag by its title bar
    /// and close. Returns the window; its content goes in
    /// [`Self::window_body`]. Emits [`Event::Closed`] when the close
    /// button is clicked — the game decides what closing means.
    pub fn window(&mut self, parent: ElementId, title: &str, x: Fixed, y: Fixed) -> ElementId {
        let id = self.make(parent, class::WINDOW, WidgetKind::Window, Widget::None);
        let bar = self.make(
            id,
            class::WINDOW_TITLE,
            WidgetKind::WindowTitle,
            Widget::WindowTitle { window: id },
        );
        self.label(bar, title);
        let close = self.make(
            bar,
            class::WINDOW_CLOSE,
            WidgetKind::WindowClose,
            Widget::WindowClose { window: id },
        );
        self.label(close, "x");
        let body = self.add_with(id, class::WINDOW_BODY);
        if let Some(el) = self.el_mut(body) {
            el.layout = Layout::column().growing(1);
        }
        if let Some(el) = self.el_mut(id) {
            el.layout = Layout {
                axis: Axis::Column,
                offset: Edges {
                    left: x,
                    top: y,
                    ..Edges::ZERO
                },
                ..Layout::absolute(Anchors::TOP_LEFT)
            };
            el.widget = Widget::Window { body };
            el.hit = HitMode::Block;
        }
        id
    }

    /// The content area of a window.
    #[must_use]
    pub fn window_body(&self, window: ElementId) -> ElementId {
        match self.el(window).map(|el| &el.widget) {
            Some(&Widget::Window { body }) => body,
            _ => window,
        }
    }

    /// A tree: a column of rows that can hold nested rows.
    pub fn tree(&mut self, parent: ElementId) -> ElementId {
        let id = self.make(
            parent,
            "tree",
            WidgetKind::Tree,
            Widget::Tree { selected: None },
        );
        if let Some(el) = self.el_mut(id) {
            el.layout = Layout::column();
        }
        id
    }

    /// Add a row to a tree, or under another row. Returns the row. A
    /// row with children shows an arrow and expands on click or with
    /// right/left; selecting a row emits [`Event::Changed`] on the tree
    /// with the row as an `Element`.
    pub fn tree_item(&mut self, parent: ElementId, text: &str) -> ElementId {
        let (tree, container) = match self.el(parent).map(|el| &el.widget) {
            Some(&Widget::TreeItem {
                tree, body, arrow, ..
            }) => {
                self.set_text(arrow, ">");
                (tree, body)
            }
            _ => (parent, parent),
        };
        let wrapper = self.add(container);
        if let Some(el) = self.el_mut(wrapper) {
            el.layout = Layout::column();
        }
        let row = self.make(
            wrapper,
            class::TREE_ITEM,
            WidgetKind::TreeItem,
            Widget::None,
        );
        let arrow = self.label(row, "");
        self.add_class(arrow, class::TREE_ARROW);
        self.label(row, text);
        let body = self.add(wrapper);
        if let Some(el) = self.el_mut(body) {
            el.layout = Layout::column();
            el.layout.margin.left = f(20);
            el.visible = false;
        }
        if let Some(el) = self.el_mut(row) {
            el.widget = Widget::TreeItem {
                tree,
                body,
                arrow,
                expanded: false,
            };
        }
        row
    }

    /// Expand or collapse a tree row.
    pub fn set_expanded(&mut self, row: ElementId, expanded: bool) {
        let Some(el) = self.el_mut(row) else {
            return;
        };
        let Widget::TreeItem {
            body,
            arrow,
            expanded: own,
            ..
        } = &mut el.widget
        else {
            return;
        };
        *own = expanded;
        let (body, arrow) = (*body, *arrow);
        let has_children = !self.children(body).is_empty();
        self.set_visible(body, expanded);
        self.set_state(row, State::OPEN, expanded);
        if has_children {
            self.set_text(arrow, if expanded { "v" } else { ">" });
        }
    }

    /// A row of input prompts: a key cap or button glyph and a verb for
    /// each entry. The glyphs follow the device that last gave input.
    pub fn prompt_row(&mut self, parent: ElementId, prompts: &[Prompt<'_>]) -> ElementId {
        let row = self.add_with(parent, class::PROMPT_ROW);
        self.set_hit_mode(row, HitMode::Pass);
        // Rows built and removed again must not pile up here.
        let mut known = core::mem::take(&mut self.prompts);
        known.retain(|(id, _, _)| self.is_live(*id));
        self.prompts = known;
        for prompt in prompts {
            let pair = self.add(row);
            if let Some(el) = self.el_mut(pair) {
                el.layout.gap = f(8);
                el.layout.align = AlignItems::Center;
            }
            let glyph = self.add_with(pair, class::PROMPT_GLYPH);
            let shown = if self.last_device == InputDevice::Gamepad {
                prompt.pad
            } else {
                prompt.key
            };
            self.label(glyph, shown);
            let glyph_label = self.children(glyph).first().copied().unwrap_or(glyph);
            self.prompts
                .push((glyph_label, prompt.key.to_owned(), prompt.pad.to_owned()));
            let verb = self.label(pair, prompt.label);
            self.add_class(verb, class::PROMPT_LABEL);
        }
        row
    }

    /// Swap every prompt glyph to match the device now in use.
    pub(crate) fn refresh_prompts(&mut self) {
        let pad = self.last_device == InputDevice::Gamepad;
        let mut prompts = core::mem::take(&mut self.prompts);
        prompts.retain(|(id, _, _)| self.is_live(*id));
        for (id, key, glyph) in &prompts {
            self.set_text(*id, if pad { glyph } else { key });
        }
        self.prompts = prompts;
    }

    /// Attach the element to a point in the world: each update it is
    /// moved so its pivot sits on the point's screen projection. The
    /// element should be absolutely positioned.
    pub fn set_world_anchor(&mut self, id: ElementId, anchor: Option<WorldAnchor>) {
        let Some(el) = self.el_mut(id) else {
            return;
        };
        el.world = anchor;
        if anchor.is_none() {
            el.shift = (Fixed::ZERO, Fixed::ZERO);
            el.culled = false;
        }
        self.anchored.retain(|other| *other != id);
        if anchor.is_some() {
            self.anchored.push(id);
        }
    }

    /// Set the combined view-projection matrix world anchors project
    /// through, column-major, in the engine's clip convention (x right,
    /// y down, visible when `w > 0`).
    pub fn set_view_projection(&mut self, matrix: [Fixed; 16]) {
        self.view_projection = matrix;
    }

    /// Where a world-anchored element's point projects to, in logical
    /// pixels and before any clamping, and whether it is behind the
    /// view: what an edge marker needs to point the right way.
    #[must_use]
    pub fn anchor_projection(&self, id: ElementId) -> Option<(Fixed, Fixed, bool)> {
        let anchor = self.el(id).and_then(|el| el.world)?;
        Some(self.project(anchor.point))
    }

    /// Whether a world-anchored element's point is currently behind the
    /// view or off screen.
    #[must_use]
    pub fn anchor_off_screen(&self, id: ElementId) -> bool {
        let Some(anchor) = self.el(id).and_then(|el| el.world) else {
            return false;
        };
        let (x, y, behind) = self.project(anchor.point);
        let (width, height) = self.logical_size();
        behind || x < Fixed::ZERO || y < Fixed::ZERO || x > width || y > height
    }

    /// Project a world point to logical screen pixels; the flag says
    /// whether it is behind the view.
    fn project(&self, point: [Fixed; 3]) -> (Fixed, Fixed, bool) {
        let m = &self.view_projection;
        let row =
            |r: usize| m[r] * point[0] + m[4 + r] * point[1] + m[8 + r] * point[2] + m[12 + r];
        let (cx, cy, cw) = (row(0), row(1), row(3));
        let (width, height) = self.logical_size();
        let behind = cw <= fx::ratio(1, 1024);
        let w = if behind {
            cw.abs().max(fx::ratio(1, 1024))
        } else {
            cw
        };
        let half = fx::ratio(1, 2);
        let mut ndc = (cx / w, cy / w);
        if behind {
            // A point behind the view projects mirrored: flip it back so
            // a clamped marker points the way the player must turn.
            ndc = (-ndc.0, -ndc.1);
        }
        (
            (ndc.0 * half + half) * width,
            (ndc.1 * half + half) * height,
            behind,
        )
    }

    pub(crate) fn project_anchors(&mut self) {
        if self.anchored.is_empty() {
            return;
        }
        let mut anchored = core::mem::take(&mut self.anchored);
        anchored.retain(|id| self.is_live(*id));
        let (width, height) = self.logical_size();
        for &id in &anchored {
            let Some(index) = self.idx(id) else {
                continue;
            };
            let Some(anchor) = self.els[index as usize].world else {
                continue;
            };
            let (mut x, mut y, behind) = self.project(anchor.point);
            let mut culled = false;
            if let Some(margin) = anchor.clamp_margin {
                if behind {
                    // Push it to the nearest edge in its direction.
                    let (cx, cy) = (width / f(2), height / f(2));
                    let (dx, dy) = (x - cx, y - cy);
                    let reach = dx.abs().max(dy.abs()).max(Fixed::ONE);
                    x = cx + dx * (width.max(height)) / reach;
                    y = cy + dy * (width.max(height)) / reach;
                }
                x = x.clamp(margin, (width - margin).max(margin));
                y = y.clamp(margin, (height - margin).max(margin));
            } else if behind && anchor.hide_behind {
                culled = true;
            }
            let el = &self.els[index as usize];
            let pivot = el.c_layout.pivot;
            let home = (
                el.rect.x + el.rect.width * pivot.0,
                el.rect.y + el.rect.height * pivot.1,
            );
            let parent = el.parent;
            let carried = if parent == NIL {
                (Fixed::ZERO, Fixed::ZERO)
            } else {
                let (dx, dy) = self.displacement(parent);
                let scroll = self.els[parent as usize].scroll;
                (dx - scroll.0, dy - scroll.1)
            };
            let shift = (
                fx::round(x + anchor.offset.0 - home.0 - carried.0),
                fx::round(y + anchor.offset.1 - home.1 - carried.1),
            );
            let el = &mut self.els[index as usize];
            el.shift = shift;
            el.culled = culled;
        }
        self.anchored = anchored;
    }

    /// What kind of widget the element is.
    #[must_use]
    pub fn kind(&self, id: ElementId) -> WidgetKind {
        self.el(id).map_or(WidgetKind::None, |el| el.kind)
    }

    // ----- values -----------------------------------------------------

    /// The value of a slider, progress bar, pip meter or hold button.
    #[must_use]
    pub fn value(&self, id: ElementId) -> Option<Fixed> {
        match &self.el(id)?.widget {
            Widget::Slider { value, .. } | Widget::Progress { value, .. } => Some(*value),
            Widget::Pips { filled } => Some(f(i32::try_from(*filled).unwrap_or(0))),
            Widget::Hold { duration, held, .. } => Some(fx::div(*held, *duration)),
            _ => None,
        }
    }

    /// Set the value of a slider (clamped and snapped), a progress bar
    /// (`[0, 1]`) or a pip meter (a count). No event is emitted.
    pub fn set_value(&mut self, id: ElementId, value: Fixed) {
        let Some(index) = self.idx(id) else {
            return;
        };
        match &mut self.els[index as usize].widget {
            Widget::Slider {
                min,
                max,
                step,
                value: own,
                fill,
                thumb,
                ..
            } => {
                let mut next = value.clamp(*min, *max);
                if *step > Fixed::ZERO {
                    next = (*min + fx::round((next - *min) / *step) * *step).clamp(*min, *max);
                }
                *own = next;
                let fraction = fx::div(next - *min, *max - *min);
                let (fill, thumb) = (*fill, *thumb);
                if let Some(el) = self.el_mut(fill) {
                    el.layout.anchors.max.0 = fraction;
                    el.style_dirty = true;
                }
                if let Some(el) = self.el_mut(thumb) {
                    el.layout.anchors.min.0 = fraction;
                    el.layout.anchors.max.0 = fraction;
                    el.style_dirty = true;
                }
                self.style_dirty = true;
            }
            Widget::Progress { value: own, fill } => {
                let next = value.clamp(Fixed::ZERO, Fixed::ONE);
                if *own != next {
                    *own = next;
                    let fill = *fill;
                    if let Some(layout) = self.layout_mut(fill) {
                        layout.width = Length::Percent(next * f(100));
                    }
                }
            }
            Widget::Pips { filled } => {
                let next = u32::try_from(value.trunc_int().max(0)).unwrap_or(0);
                *filled = next;
                let children = self.els[index as usize].children.clone();
                for (at, pip) in children.iter().enumerate() {
                    self.set_state(*pip, State::CHECKED, (at as u32) < next);
                }
            }
            _ => {}
        }
    }

    /// Whether a toggle, checkbox or radio is on.
    #[must_use]
    pub fn is_checked(&self, id: ElementId) -> bool {
        matches!(
            self.el(id).map(|el| &el.widget),
            Some(Widget::Toggle { checked: true } | Widget::Radio { checked: true, .. })
        )
    }

    /// Turn a toggle, checkbox or radio on or off. Turning a radio on
    /// turns the rest of its group off. No event is emitted.
    pub fn set_checked(&mut self, id: ElementId, checked: bool) {
        let Some(index) = self.idx(id) else {
            return;
        };
        match &mut self.els[index as usize].widget {
            Widget::Toggle { checked: own } => *own = checked,
            Widget::Radio {
                group,
                checked: own,
            } => {
                *own = checked;
                let group = *group;
                if checked {
                    for other in 0..self.els.len() {
                        if other == index as usize || !self.els[other].live {
                            continue;
                        }
                        if let Widget::Radio {
                            group: theirs,
                            checked: on,
                        } = &mut self.els[other].widget
                            && *theirs == group
                            && *on
                        {
                            *on = false;
                            self.set_state_at(
                                u32::try_from(other).unwrap_or(0),
                                State::CHECKED,
                                false,
                            );
                        }
                    }
                }
            }
            _ => return,
        }
        self.set_state_at(index, State::CHECKED, checked);
    }

    /// The selected index of a tab container, dropdown or virtual list.
    #[must_use]
    pub fn selected(&self, id: ElementId) -> Option<u32> {
        match &self.el(id)?.widget {
            Widget::Tabs { selected, .. } => Some(*selected),
            Widget::Dropdown(state) | Widget::Selector(state) => Some(state.selected),
            Widget::Scroll(state) => state.selected,
            _ => None,
        }
    }

    /// Select a tab, a dropdown option or a virtual list item by index.
    /// No event is emitted.
    pub fn set_selected(&mut self, id: ElementId, selected: u32) {
        let Some(index) = self.idx(id) else {
            return;
        };
        match &mut self.els[index as usize].widget {
            Widget::Tabs {
                selected: own, bar, ..
            } => {
                *own = selected;
                let bar = *bar;
                let headers = self.children(bar).to_vec();
                for header in headers {
                    if let Some(&Widget::TabHeader {
                        index: at, page, ..
                    }) = self.el(header).map(|el| &el.widget)
                    {
                        self.set_state(header, State::SELECTED, at == selected);
                        self.set_visible(page, at == selected);
                    }
                }
            }
            Widget::Dropdown(state) | Widget::Selector(state) => {
                let last = u32::try_from(state.options.len().saturating_sub(1)).unwrap_or(0);
                state.selected = selected.min(last);
                let text = state
                    .options
                    .get(state.selected as usize)
                    .cloned()
                    .unwrap_or_default();
                if let Some(label) = state.label {
                    self.set_plain_text(label, &text);
                }
            }
            Widget::Scroll(state) => {
                state.selected = Some(selected);
                let children = self.els[index as usize].children.clone();
                for slot in children {
                    let bound = self.el(slot).and_then(|el| el.virtual_index);
                    self.set_state(slot, State::SELECTED, bound == Some(selected));
                }
            }
            _ => {}
        }
    }

    /// The selected row of a tree.
    #[must_use]
    pub fn tree_selected(&self, tree: ElementId) -> Option<ElementId> {
        match self.el(tree)?.widget {
            Widget::Tree { selected } => selected.filter(|id| self.is_live(*id)),
            _ => None,
        }
    }

    // ----- scrolling --------------------------------------------------

    /// The scroll bar style in force: the game's, or the theme's.
    #[must_use]
    pub fn scrollbar_style(&self) -> ScrollbarStyle {
        self.scrollbar.unwrap_or(ScrollbarStyle {
            thickness: f(6),
            inset: f(3),
            min_length: f(24),
            radius: f(3),
            color: self.tokens.text_muted.with_alpha(150),
        })
    }

    /// Style every scroll bar; `None` goes back to following the theme.
    pub fn set_scrollbar_style(&mut self, style: Option<ScrollbarStyle>) {
        self.scrollbar = style.map(|style| ScrollbarStyle {
            thickness: style.thickness.max(Fixed::ZERO),
            inset: style.inset.max(Fixed::ZERO),
            min_length: style.min_length.max(Fixed::ONE),
            radius: style.radius.max(Fixed::ZERO),
            color: style.color,
        });
    }

    /// How far a scroll view's content is scrolled, logical pixels.
    #[must_use]
    pub fn scroll_offset(&self, id: ElementId) -> (Fixed, Fixed) {
        self.el(id)
            .map_or((Fixed::ZERO, Fixed::ZERO), |el| el.scroll)
    }

    /// The furthest a scroll view can scroll on each axis.
    #[must_use]
    pub fn scroll_limit(&self, id: ElementId) -> (Fixed, Fixed) {
        let Some(el) = self.el(id) else {
            return (Fixed::ZERO, Fixed::ZERO);
        };
        let inner = el.rect.inset(el.c_layout.padding);
        (
            (el.content.0 - inner.width).max(Fixed::ZERO),
            (el.content.1 - inner.height).max(Fixed::ZERO),
        )
    }

    /// Scroll a view to an offset, clamped to its content.
    pub fn scroll_to(&mut self, id: ElementId, x: Fixed, y: Fixed) {
        let limit = self.scroll_limit(id);
        let Some(el) = self.el_mut(id) else {
            return;
        };
        // Kept to the fraction of a pixel: drawing snaps to the pixel
        // grid, and rounding here would lose part of every small step.
        let next = (
            x.max(Fixed::ZERO).min(limit.0),
            y.max(Fixed::ZERO).min(limit.1),
        );
        if next != el.scroll {
            el.scroll = next;
            self.emit(Event::Scrolled(id));
        }
    }

    /// Scroll a virtual list so that item `index` is in view.
    pub fn scroll_to_item(&mut self, id: ElementId, index: u32) {
        let Some(el) = self.el(id) else {
            return;
        };
        let Some((columns, _, item_height, gap)) = el.virtual_content else {
            return;
        };
        let inner = el.rect.inset(el.c_layout.padding);
        let row = f(i32::try_from(index / columns.max(1)).unwrap_or(0));
        let top = row * (item_height + gap);
        let scroll = el.scroll;
        if top < scroll.1 {
            self.scroll_to(id, scroll.0, top);
        } else if top + item_height > scroll.1 + inner.height {
            self.scroll_to(id, scroll.0, top + item_height - inner.height);
        }
    }

    /// The scroll bar thumbs of a view, in its own unscrolled layout
    /// space: `(vertical, horizontal)`, each present when that axis
    /// overflows.
    pub(crate) fn scroll_bars(&self, index: u32) -> (Option<Rect>, Option<Rect>) {
        let style = self.scrollbar_style();
        let (thick, inset) = (style.thickness, style.inset);
        let el = &self.els[index as usize];
        let rect = el.rect;
        let inner = rect.inset(el.c_layout.padding);
        let limit = (
            (el.content.0 - inner.width).max(Fixed::ZERO),
            (el.content.1 - inner.height).max(Fixed::ZERO),
        );
        let vertical = (limit.1 > Fixed::ZERO && el.content.1 > Fixed::ZERO).then(|| {
            let track = (rect.height - inset - inset).max(Fixed::ZERO);
            let length = (track * inner.height / el.content.1)
                .max(style.min_length)
                .min(track);
            let travel = track - length;
            Rect::new(
                rect.right() - thick - inset,
                rect.y + inset + travel * el.scroll.1 / limit.1,
                thick,
                length,
            )
        });
        let horizontal = (limit.0 > Fixed::ZERO && el.content.0 > Fixed::ZERO).then(|| {
            let track = (rect.width - inset - inset).max(Fixed::ZERO);
            let length = (track * inner.width / el.content.0)
                .max(style.min_length)
                .min(track);
            let travel = track - length;
            Rect::new(
                rect.x + inset + travel * el.scroll.0 / limit.0,
                rect.bottom() - thick - inset,
                length,
                thick,
            )
        });
        (vertical, horizontal)
    }

    /// A press on a scroll bar of the view around `hit` starts a thumb
    /// drag (jumping the thumb to the pointer when the track was hit).
    pub(crate) fn scroll_bar_press(&mut self, hit: u32) -> bool {
        let Some(view) = self.ancestor_where(hit, |el| el.kind == WidgetKind::ScrollView) else {
            return false;
        };
        let (dx, dy) = self.displacement(view);
        let (x, y) = (self.pointer.0 - dx, self.pointer.1 - dy);
        let rect = self.els[view as usize].rect;
        let (vertical, horizontal) = self.scroll_bars(view);
        let id = self.id_at(view);
        if let Some(thumb) = vertical
            && x >= thumb.x - f(4)
            && x < rect.right()
        {
            let grab = if thumb.contains_point(thumb.x, y) {
                y - thumb.y
            } else {
                thumb.height / f(2)
            };
            self.capture = Capture::ScrollThumb {
                id,
                vertical: true,
                grab,
            };
            self.scroll_thumb_drag(id, true, grab);
            return true;
        }
        if let Some(thumb) = horizontal
            && y >= thumb.y - f(4)
            && y < rect.bottom()
        {
            let grab = if thumb.contains_point(x, thumb.y) {
                x - thumb.x
            } else {
                thumb.width / f(2)
            };
            self.capture = Capture::ScrollThumb {
                id,
                vertical: false,
                grab,
            };
            self.scroll_thumb_drag(id, false, grab);
            return true;
        }
        false
    }

    pub(crate) fn scroll_thumb_drag(&mut self, id: ElementId, vertical: bool, grab: Fixed) {
        let Some(index) = self.idx(id) else {
            return;
        };
        let (dx, dy) = self.displacement(index);
        let el = &self.els[index as usize];
        let rect = el.rect;
        let limit = self.scroll_limit(id);
        let (bar_v, bar_h) = self.scroll_bars(index);
        let scroll = el.scroll;
        let inset = self.scrollbar_style().inset;
        if vertical {
            let Some(thumb) = bar_v else {
                return;
            };
            let travel = rect.height - inset - inset - thumb.height;
            let at = self.pointer.1 - dy - grab - rect.y - inset;
            self.scroll_to(id, scroll.0, fx::div(at * limit.1, travel));
        } else {
            let Some(thumb) = bar_h else {
                return;
            };
            let travel = rect.width - inset - inset - thumb.width;
            let at = self.pointer.0 - dx - grab - rect.x - inset;
            self.scroll_to(id, fx::div(at * limit.0, travel), scroll.1);
        }
    }

    /// Put dragged content at an offset. The first call of a drag
    /// notes where the content was, for the velocity estimate.
    pub(crate) fn scroll_by_drag(&mut self, id: ElementId, to: (Fixed, Fixed)) {
        let before = self.scroll_offset(id);
        if let Some(el) = self.el_mut(id)
            && let Widget::Scroll(state) = &mut el.widget
            && !state.dragging
        {
            state.dragging = true;
            state.drag_from = before;
            state.velocity = (Fixed::ZERO, Fixed::ZERO);
        }
        self.scroll_to(id, to.0, to.1);
    }

    /// A drag of the view's content ended. `still` drops the velocity:
    /// the release of a press that never moved, or a cancel.
    pub(crate) fn scroll_release(&mut self, id: ElementId, still: bool) {
        if let Some(el) = self.el_mut(id)
            && let Widget::Scroll(state) = &mut el.widget
        {
            state.dragging = false;
            if still {
                state.velocity = (Fixed::ZERO, Fixed::ZERO);
            }
        }
    }

    /// Stop the coasting of every scroll view around `index`.
    pub(crate) fn stop_coasting(&mut self, index: u32) {
        let mut at = index;
        loop {
            if let Widget::Scroll(state) = &mut self.els[at as usize].widget
                && !state.dragging
            {
                state.velocity = (Fixed::ZERO, Fixed::ZERO);
            }
            at = self.els[at as usize].parent;
            if at == NIL {
                return;
            }
        }
    }

    /// Scroll the nearest view around `top` that can still move in the
    /// wheel's direction.
    pub(crate) fn wheel_scroll(&mut self, top: u32, dx: Fixed, dy: Fixed) {
        let mut at = top;
        loop {
            if self.els[at as usize].kind == WidgetKind::ScrollView {
                let id = self.id_at(at);
                let limit = self.scroll_limit(id);
                let scroll = self.els[at as usize].scroll;
                let want = (scroll.0 + dx * f(WHEEL_STEP), scroll.1 + dy * f(WHEEL_STEP));
                let next = (
                    want.0.clamp(Fixed::ZERO, limit.0),
                    want.1.clamp(Fixed::ZERO, limit.1),
                );
                if next != scroll {
                    if let Widget::Scroll(state) = &mut self.els[at as usize].widget {
                        state.velocity = (Fixed::ZERO, Fixed::ZERO);
                    }
                    self.scroll_to(id, next.0, next.1);
                    return;
                }
            }
            at = self.els[at as usize].parent;
            if at == NIL {
                return;
            }
        }
    }

    /// Page keys scroll the view around the focus, or under the pointer.
    pub(crate) fn page_scroll(&mut self, key: Key) {
        let from = self
            .focus()
            .or_else(|| self.hovered())
            .and_then(|id| self.idx(id));
        let Some(view) = from
            .and_then(|index| self.ancestor_where(index, |el| el.kind == WidgetKind::ScrollView))
        else {
            return;
        };
        let id = self.id_at(view);
        let el = &self.els[view as usize];
        let page = el.rect.inset(el.c_layout.padding).height * fx::ratio(9, 10);
        let scroll = el.scroll;
        let limit = self.scroll_limit(id);
        let y = match key {
            Key::PageUp => scroll.1 - page,
            Key::PageDown => scroll.1 + page,
            Key::Home => Fixed::ZERO,
            _ => limit.1,
        };
        self.scroll_to(id, scroll.0, y);
    }

    // ----- behaviour --------------------------------------------------

    /// Per-frame widget work: scroll inertia, hold buttons, toasts, the
    /// caret blink.
    pub(crate) fn tick_widgets(&mut self, dt: Fixed) {
        // Scroll views: estimate velocity while dragged, coast after.
        let mut scrollers = core::mem::take(&mut self.scrollers);
        scrollers.retain(|id| self.is_live(*id));
        for &id in &scrollers {
            let Some(index) = self.idx(id) else {
                continue;
            };
            let scroll = self.els[index as usize].scroll;
            let Widget::Scroll(state) = &mut self.els[index as usize].widget else {
                continue;
            };
            if state.dragging {
                // Speed is how far the content moved since the last
                // tick, however many pointer events that took.
                let moved = (scroll.0 - state.drag_from.0, scroll.1 - state.drag_from.1);
                state.drag_from = scroll;
                if dt > Fixed::ZERO {
                    let now = (moved.0 / dt, moved.1 / dt);
                    state.velocity = (
                        fx::lerp(state.velocity.0, now.0, fx::ratio(1, 2)),
                        fx::lerp(state.velocity.1, now.1, fx::ratio(1, 2)),
                    );
                }
                continue;
            }
            let velocity = state.velocity;
            if velocity == (Fixed::ZERO, Fixed::ZERO) {
                continue;
            }
            // Friction: the speed falls by a factor of e roughly every
            // quarter second, and stops below a crawl.
            let keep = (Fixed::ONE - dt * f(4)).max(Fixed::ZERO);
            let mut next = (velocity.0 * keep, velocity.1 * keep);
            if next.0.abs() < f(8) {
                next.0 = Fixed::ZERO;
            }
            if next.1.abs() < f(8) {
                next.1 = Fixed::ZERO;
            }
            state.velocity = next;
            self.scroll_to(id, scroll.0 + velocity.0 * dt, scroll.1 + velocity.1 * dt);
            if self.els[index as usize].scroll == scroll
                && let Widget::Scroll(state) = &mut self.els[index as usize].widget
            {
                // Hit the end: nothing left to coast into.
                state.velocity = (Fixed::ZERO, Fixed::ZERO);
            }
        }
        self.scrollers = scrollers;

        // Hold buttons fill while held and fire when full.
        if !self.holds.is_empty() {
            let mut holds = core::mem::take(&mut self.holds);
            holds.retain(|id| self.is_live(*id));
            for &id in &holds {
                let Some(index) = self.idx(id) else {
                    continue;
                };
                let down = self.reachable(index)
                    && (self.pressed == Some(id) || (self.submit_held && self.focus == Some(id)));
                let Widget::Hold {
                    duration,
                    held,
                    fill,
                } = &mut self.els[index as usize].widget
                else {
                    continue;
                };
                let before = *held;
                let mut fired = false;
                if down && before >= Fixed::ZERO {
                    *held = before + dt;
                    if *held >= *duration {
                        // Negative marks "fired, waiting for release".
                        *held = -Fixed::ONE;
                        fired = true;
                    }
                } else if !down {
                    *held = Fixed::ZERO;
                }
                let fraction = fx::div((*held).max(Fixed::ZERO), *duration).min(Fixed::ONE);
                let fill = *fill;
                if *held != before
                    && let Some(layout) = self.layout_mut(fill)
                {
                    layout.anchors.max.0 = fraction;
                }
                if fired {
                    self.record(4, id, 0);
                    self.emit(Event::Submit(id));
                }
            }
            self.holds = holds;
        }

        // Modals removed behind the stack's back leave it; with a pad or
        // keys in hand, an open modal with nothing focused takes focus
        // on its first control, so the player is never stranded.
        if !self.modals.is_empty() {
            // A plate that died without `close_modal` — its content was
            // cleared from above, say — takes its backdrop with it.
            let mut at = 0;
            while at < self.modals.len() {
                let modal = self.modals[at];
                if self.is_live(modal.panel) && self.is_live(modal.backdrop) {
                    at += 1;
                } else {
                    self.modals.remove(at);
                    self.remove(modal.panel);
                    self.remove(modal.backdrop);
                }
            }
            if self.last_device != InputDevice::Pointer
                && self.focus().is_none()
                && let Some(panel) = self.top_modal().and_then(|panel| self.idx(panel))
                && let Some(first) = self.first_focusable(panel, 0)
            {
                let first = self.id_at(first);
                self.set_focus_visible(true);
                self.set_focus(Some(first));
            }
        }

        // Toasts expire.
        if !self.toasts.is_empty() {
            let mut toasts = core::mem::take(&mut self.toasts);
            let mut expired = Vec::new();
            toasts.retain_mut(|(id, remaining)| {
                *remaining -= dt;
                if *remaining <= Fixed::ZERO {
                    expired.push(*id);
                    false
                } else {
                    true
                }
            });
            self.toasts = toasts;
            for id in expired {
                if self.remove(id) {
                    self.emit(Event::ToastExpired(id));
                }
            }
        }

        if let Some(index) = self.focus().and_then(|id| self.idx(id))
            && let Widget::TextInput(state) = &mut self.els[index as usize].widget
        {
            state.blink += dt;
        }
    }

    /// Bind the visible rows of every virtual list, creating and
    /// recycling row elements. Answers whether any row changed.
    ///
    /// A row given a new item is held back from drawing until the next
    /// update has laid out what the game puts in it, so a recycled row
    /// never shows its previous item. On a refresh (or a count change)
    /// a row whose item is still in view keeps it: it is bound again in
    /// place, neither hidden nor unfocused. A focused row that scrolls
    /// out hands focus to the nearest row still in view.
    pub(crate) fn realise_virtual(&mut self, metrics: &dyn TextMetrics) -> bool {
        let mut any = false;
        for at in 0..self.scrollers.len() {
            let id = self.scrollers[at];
            let Some(index) = self.idx(id) else {
                continue;
            };
            let el = &self.els[index as usize];
            let Some((columns, _, item_height, gap)) = el.virtual_content else {
                continue;
            };
            if !el.shown_at_all() {
                continue;
            }
            let count = el.virtual_count;
            let inner = el.rect.inset(el.c_layout.padding);
            let extent = (item_height + gap).max(Fixed::ONE);
            let columns = columns.clamp(1, MAX_VIRTUAL_COLUMNS);
            let columns64 = i64::from(columns);
            let top = el.scroll.1.max(Fixed::ZERO);
            let first_row = (fx::floor(top / extent).trunc_int() - 1).max(0);
            let last_row = fx::floor((top + inner.height) / extent).trunc_int() + 1;
            let first = u32::try_from(first_row.saturating_mul(columns64))
                .unwrap_or(u32::MAX)
                .min(count);
            // However tall the view and small the items, the rows kept
            // as elements are bounded.
            let last = u32::try_from((last_row + 1).saturating_mul(columns64))
                .unwrap_or(u32::MAX)
                .min(count)
                .min(first.saturating_add(MAX_REALISED));
            // The rows wholly in view, for handing focus on.
            let seen_first = fx::floor((top + extent - Fixed::EPSILON) / extent).trunc_int();
            let seen_last =
                (fx::floor((top + inner.height) / extent).trunc_int() - 1).max(seen_first);
            let (refresh, selected) = match &mut self.els[index as usize].widget {
                Widget::Scroll(state) => {
                    let refresh = core::mem::take(&mut state.refresh);
                    let range = Some((first, last, count));
                    if !refresh && state.realised == range && state.pending_focus.is_none() {
                        continue;
                    }
                    state.realised = range;
                    (refresh, state.selected)
                }
                _ => (false, None),
            };

            // Free the rows that scrolled out; note which items are held.
            let mut slots = core::mem::take(&mut self.scratch_ids);
            slots.clear();
            slots.extend_from_slice(&self.els[index as usize].children);
            let mut held = core::mem::take(&mut self.scratch_flags);
            held.clear();
            held.resize((last - first) as usize, false);
            let mut spare = core::mem::take(&mut self.scratch_spare);
            spare.clear();
            let mut changed = false;
            let mut focus_left = None;
            for slot in &slots {
                let Some(slot_index) = self.idx(*slot) else {
                    continue;
                };
                match self.els[slot_index as usize].virtual_index {
                    Some(item)
                        if item >= first && item < last && !held[(item - first) as usize] =>
                    {
                        held[(item - first) as usize] = true;
                        // Refreshed, a row that keeps its item is bound
                        // again where it stands: it stays drawn (it shows
                        // the same item, at worst its data from a frame
                        // ago) and keeps focus.
                        if refresh {
                            let slot = *slot;
                            self.set_state(slot, State::SELECTED, selected == Some(item));
                            self.emit(Event::BindItem {
                                list: id,
                                element: slot,
                                index: item,
                            });
                        }
                    }
                    Some(item) => {
                        self.els[slot_index as usize].virtual_index = None;
                        self.els[slot_index as usize].visible = false;
                        if self.focus == Some(*slot) {
                            focus_left = Some(item);
                            self.set_focus(None);
                        }
                        spare.push(*slot);
                        changed = true;
                    }
                    None => {
                        if self.els[slot_index as usize].kind == WidgetKind::ListItem {
                            spare.push(*slot);
                        }
                    }
                }
            }
            for item in first..last {
                if held[(item - first) as usize] {
                    continue;
                }
                let slot = spare.pop().unwrap_or_else(|| {
                    self.make(
                        id,
                        class::LIST_ITEM,
                        WidgetKind::ListItem,
                        Widget::ListItem { list: id },
                    )
                });
                if let Some(el) = self.el_mut(slot) {
                    el.virtual_index = Some(item);
                    el.visible = true;
                }
                self.hold_back(slot);
                self.set_state(slot, State::SELECTED, selected == Some(item));
                self.emit(Event::BindItem {
                    list: id,
                    element: slot,
                    index: item,
                });
                changed = true;
            }
            self.scratch_ids = slots;
            self.scratch_flags = held;
            self.scratch_spare = spare;
            if changed {
                self.restyle();
                self.rearrange(index, metrics);
                any = true;
            }
            // Focus that was on a row now scrolled away goes to the row
            // of the same column nearest to it that is in view.
            if let Some(item) = focus_left
                && count > 0
            {
                let row = (i64::from(item) / columns64).clamp(seen_first, seen_last);
                let wanted = u32::try_from(row * columns64 + i64::from(item) % columns64)
                    .unwrap_or(u32::MAX)
                    .min(count - 1);
                if let Widget::Scroll(state) = &mut self.els[index as usize].widget {
                    state.pending_focus = Some(wanted);
                }
            }
            let pending = match &self.els[index as usize].widget {
                Widget::Scroll(state) => state.pending_focus,
                _ => None,
            };
            if let Some(wanted) = pending {
                let slot = self.els[index as usize]
                    .children
                    .iter()
                    .copied()
                    .find(|slot| self.el(*slot).and_then(|el| el.virtual_index) == Some(wanted));
                if let Widget::Scroll(state) = &mut self.els[index as usize].widget {
                    // Asked once: an item that is not realised by now is
                    // not coming.
                    state.pending_focus = None;
                }
                if slot.is_some() {
                    self.set_focus(slot);
                }
            }
        }
        self.measure_text_input(metrics);
        any
    }

    /// Resolve the focused text field's pending pointer position and
    /// measure its caret, now that metrics are at hand.
    fn measure_text_input(&mut self, metrics: &dyn TextMetrics) {
        let Some(index) = self.focus().and_then(|id| self.idx(id)) else {
            return;
        };
        let el = &mut self.els[index as usize];
        let Widget::TextInput(state) = &mut el.widget else {
            return;
        };
        let Some(content) = &el.text else {
            return;
        };
        let style = el.text_style;
        let shaper = Shaper {
            metrics,
            style: super::TextStyle {
                size: style.size * self.text_scale,
                ..style
            },
            text_scale: self.text_scale,
            spans: &[],
        };
        let text = content.plain.as_str();
        let total = u32::try_from(text.len()).unwrap_or(u32::MAX);
        // A press places both ends of the selection; a drag — even one
        // that arrived in the same frame as its press — then moves the
        // caret away from that anchor.
        if let Some(x) = state.pending_press.take() {
            state.caret = shaper.offset_at(text, 0, total, x);
            state.anchor = state.caret;
            state.blink = Fixed::ZERO;
        }
        if let Some(x) = state.pending_drag.take() {
            state.caret = shaper.offset_at(text, 0, total, x);
            state.blink = Fixed::ZERO;
        }
        state.caret = state.caret.min(total);
        state.anchor = state.anchor.min(total);
        state.caret_x = shaper.width(text, 0, state.caret);
        state.anchor_x = shaper.width(text, 0, state.anchor);
        let room = (el.rect.width - el.c_layout.padding.horizontal() - f(2)).max(Fixed::ZERO);
        if state.caret_x - state.scroll > room {
            state.scroll = state.caret_x - room;
        }
        if state.caret_x - state.scroll < Fixed::ZERO {
            state.scroll = state.caret_x;
        }
        let full = shaper.width(text, 0, total);
        state.scroll = state
            .scroll
            .min((full - room).max(Fixed::ZERO))
            .max(Fixed::ZERO);
    }

    /// A press landed on `target`: start whatever its widget does while
    /// the pointer is down.
    pub(crate) fn widget_press(&mut self, target: u32) {
        let id = self.id_at(target);
        match &self.els[target as usize].widget {
            Widget::Slider { .. } => {
                self.capture = Capture::Slider(id);
                self.slider_drag(id);
            }
            Widget::TextInput(_) => {
                self.capture = Capture::TextSelect(id);
                self.text_pointer(id, false);
            }
            &Widget::WindowTitle { window } => {
                self.bring_to_front(window);
                if let Some(el) = self.el(window) {
                    self.capture = Capture::WindowMove {
                        id: window,
                        press: self.pointer,
                        start_offset: el.layout.offset,
                        start_rect: el.rect,
                    };
                }
            }
            _ => {}
        }
    }

    pub(crate) fn slider_drag(&mut self, id: ElementId) {
        let Some(&Widget::Slider {
            min,
            max,
            rail,
            value,
            ..
        }) = self.el(id).map(|el| &el.widget)
        else {
            return;
        };
        let Some(rect) = self.rect(rail) else {
            return;
        };
        let fraction = fx::div(self.pointer.0 - rect.x, rect.width).clamp(Fixed::ZERO, Fixed::ONE);
        self.set_value(id, min + (max - min) * fraction);
        let now = self.value(id).unwrap_or(value);
        if now != value {
            self.changed(id, Value::Number(now));
        }
    }

    /// Move a window with the pointer. Everything is measured from the
    /// press — the pointer then, the window's offset and box then — and
    /// nothing is read from the layout during the drag, so any number of
    /// moves between two layouts lands the window in the same place.
    pub(crate) fn window_drag(
        &mut self,
        id: ElementId,
        press: (Fixed, Fixed),
        start_offset: Edges,
        start_rect: Rect,
    ) {
        let Some(offset) = self.el(id).map(|el| el.layout.offset) else {
            return;
        };
        // Keep the title bar reachable: the window may not leave the
        // screen by more than its own size minus a grip. (On a screen
        // smaller than the grip the bounds cross; the lower one wins.)
        let (width, height) = self.logical_size();
        let x = (start_rect.x + self.pointer.0 - press.0)
            .min(width - f(40))
            .max(f(40) - start_rect.width);
        let y = (start_rect.y + self.pointer.1 - press.1)
            .min(height - f(32))
            .max(Fixed::ZERO);
        let next = Edges {
            left: start_offset.left + fx::round(x - start_rect.x),
            top: start_offset.top + fx::round(y - start_rect.y),
            ..offset
        };
        if next != offset
            && let Some(layout) = self.layout_mut(id)
        {
            layout.offset = next;
        }
    }

    /// Activate an element as a click or a submit would.
    pub fn activate(&mut self, id: ElementId) {
        let Some(index) = self.idx(id) else {
            return;
        };
        // Hidden or disabled — itself or through an ancestor — it cannot
        // be activated, however the call got here.
        if !self.reachable(index) {
            return;
        }
        self.record(2, id, 0);
        match self.els[index as usize].widget.clone() {
            Widget::Toggle { checked } => {
                self.set_checked(id, !checked);
                self.changed(id, Value::Bool(!checked));
            }
            Widget::Radio { checked, group } => {
                if !checked {
                    let mut unchecked = core::mem::take(&mut self.scratch_ids);
                    unchecked.clear();
                    for (other, el) in self.els.iter().enumerate() {
                        if el.live
                            && other != index as usize
                            && matches!(el.widget, Widget::Radio { group: theirs, checked: true } if theirs == group)
                        {
                            unchecked.push(self.id_at(u32::try_from(other).unwrap_or(0)));
                        }
                    }
                    self.set_checked(id, true);
                    for other in &unchecked {
                        self.changed(*other, Value::Bool(false));
                    }
                    self.scratch_ids = unchecked;
                    self.changed(id, Value::Bool(true));
                }
            }
            Widget::TabHeader {
                tabs, index: at, ..
            } => {
                if self.selected(tabs) != Some(at) {
                    self.set_selected(tabs, at);
                    self.changed(tabs, Value::Int(i64::from(at)));
                }
            }
            Widget::Dropdown(_) => {
                if self.open_dropdown.is_some_and(|(owner, _)| owner == id) {
                    self.close_dropdown();
                } else {
                    self.open_dropdown_popup(id);
                }
            }
            Widget::DropdownItem { owner, index: at } => {
                // A menu's entries belong to the popup itself: every
                // choice is reported. A dropdown reports only a change.
                let menu = self
                    .el(owner)
                    .is_some_and(|el| el.kind == WidgetKind::ScrollView);
                let before = self.selected(owner);
                if !menu {
                    self.set_selected(owner, at);
                }
                self.close_dropdown();
                if menu || before != Some(at) {
                    self.changed(owner, Value::Int(i64::from(at)));
                }
            }
            Widget::TreeItem {
                tree,
                body,
                expanded,
                ..
            } => {
                if !self.children(body).is_empty() {
                    self.set_expanded(id, !expanded);
                }
                let previous = self.tree_selected(tree);
                if previous != Some(id) {
                    if let Some(previous) = previous {
                        self.set_state(previous, State::SELECTED, false);
                    }
                    self.set_state(id, State::SELECTED, true);
                    if let Some(el) = self.el_mut(tree)
                        && let Widget::Tree { selected } = &mut el.widget
                    {
                        *selected = Some(id);
                    }
                    self.changed(tree, Value::Element(id));
                }
            }
            Widget::ListItem { list } => {
                if let Some(item) = self.item_index(id) {
                    if self.selected(list) != Some(item) {
                        self.set_selected(list, item);
                        self.changed(list, Value::Int(i64::from(item)));
                    }
                    self.emit(Event::Click(id));
                }
            }
            Widget::WindowClose { window } => self.emit(Event::Closed(window)),
            Widget::SelectorArrow { owner, forward } => self.step_selector(owner, forward),
            Widget::Selector(_) => self.step_selector(id, true),
            Widget::Hold { .. }
            | Widget::Slider { .. }
            | Widget::TextInput(_)
            | Widget::WindowTitle { .. } => {}
            _ => self.emit(Event::Click(id)),
        }
    }

    /// Let the focused widget take a navigation action before focus
    /// moves. Answers whether it did.
    pub(crate) fn widget_nav(&mut self, action: NavAction) -> bool {
        let Some(id) = self.focus() else {
            return false;
        };
        let Some(index) = self.idx(id) else {
            return false;
        };
        match self.els[index as usize].widget.clone() {
            Widget::Slider {
                min,
                max,
                step,
                value,
                ..
            } => {
                let delta = if step > Fixed::ZERO {
                    step
                } else {
                    (max - min) / f(20)
                };
                let next = match action {
                    NavAction::Left => value - delta,
                    NavAction::Right => value + delta,
                    _ => return false,
                };
                self.set_value(id, next);
                let now = self.value(id).unwrap_or(value);
                if now != value {
                    self.changed(id, Value::Number(now));
                }
                true
            }
            Widget::TreeItem { body, expanded, .. } => match action {
                NavAction::Right if !expanded && !self.children(body).is_empty() => {
                    self.set_expanded(id, true);
                    true
                }
                NavAction::Left if expanded => {
                    self.set_expanded(id, false);
                    true
                }
                _ => false,
            },
            Widget::ListItem { list } => {
                let Some(item) = self.item_index(id) else {
                    return false;
                };
                let Some(el) = self.el(list) else {
                    return false;
                };
                let columns = el.virtual_content.map_or(1, |content| content.0.max(1));
                let count = el.virtual_count;
                let wanted = match action {
                    NavAction::Down => item.checked_add(columns),
                    NavAction::Up => item.checked_sub(columns),
                    NavAction::Right if columns > 1 && (item + 1) % columns != 0 => {
                        item.checked_add(1)
                    }
                    NavAction::Left if columns > 1 && item % columns != 0 => item.checked_sub(1),
                    _ => return false,
                };
                let Some(wanted) = wanted.filter(|wanted| *wanted < count) else {
                    return false;
                };
                // The row may not exist yet: scroll it in and focus it
                // when it is realised.
                self.scroll_to_item(list, wanted);
                let existing = self
                    .children(list)
                    .iter()
                    .copied()
                    .find(|slot| self.item_index(*slot) == Some(wanted));
                if let Some(slot) = existing {
                    self.set_focus(Some(slot));
                } else if let Some(el) = self.el_mut(list)
                    && let Widget::Scroll(state) = &mut el.widget
                {
                    state.pending_focus = Some(wanted);
                }
                true
            }
            Widget::Selector(_) => match action {
                NavAction::Left => {
                    self.step_selector(id, false);
                    true
                }
                NavAction::Right => {
                    self.step_selector(id, true);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Back out of whatever is on top.
    pub(crate) fn cancel(&mut self) {
        if self.open_dropdown.is_some() {
            self.close_dropdown();
        } else if let Some(panel) = self.top_modal() {
            self.emit(Event::ModalDismissed(panel));
        } else {
            self.emit(Event::Cancel);
        }
    }

    // ----- dropdown popup ---------------------------------------------

    pub(crate) fn open_popup(&self) -> Option<u32> {
        self.open_dropdown.and_then(|(_, popup)| self.idx(popup))
    }

    fn open_dropdown_popup(&mut self, id: ElementId) {
        self.close_dropdown();
        let Some(rect) = self.rect(id) else {
            return;
        };
        let Some(Widget::Dropdown(state)) = self.el(id).map(|el| el.widget.clone()) else {
            return;
        };
        let layer = self.popup_layer;
        // The popup is placed inside its layer, which is inset by the
        // safe area: positions on screen are made relative to it.
        let origin = self
            .rect(layer)
            .map_or((Fixed::ZERO, Fixed::ZERO), |layer| (layer.x, layer.y));
        let popup = self.scroll_view(layer);
        self.add_class(popup, class::DROPDOWN_POPUP);
        let row_height = self.tokens.control_height * f(4) / f(5);
        let wanted = row_height * f(i32::try_from(state.options.len()).unwrap_or(0)) + f(8);
        let (_, screen_height) = self.logical_size();
        let below = screen_height - rect.bottom() - f(12);
        let above = rect.y - f(12);
        let open_up = wanted > below && above > below;
        let height = wanted.min(if open_up { above } else { below }).min(f(360));
        if let Some(el) = self.el_mut(popup) {
            el.layout = Layout {
                position: Position::Absolute,
                anchors: Anchors::TOP_LEFT,
                offset: Edges {
                    left: rect.x - origin.0,
                    top: if open_up {
                        rect.y - height - f(4)
                    } else {
                        rect.bottom() + f(4)
                    } - origin.1,
                    ..Edges::ZERO
                },
                width: Length::Px(rect.width),
                max_height: Length::Px(height),
                overflow: Overflow::Clip,
                ignore_safe_area: true,
                ..Layout::column()
            };
            el.scope = Some(true);
        }
        let mut chosen = None;
        for (at, option) in state.options.iter().enumerate() {
            let at = u32::try_from(at).unwrap_or(0);
            let item = self.make(
                popup,
                class::DROPDOWN_ITEM,
                WidgetKind::DropdownItem,
                Widget::DropdownItem {
                    owner: id,
                    index: at,
                },
            );
            self.label_plain(item, option);
            if at == state.selected {
                self.set_state(item, State::SELECTED, true);
                chosen = Some(item);
            }
        }
        self.open_dropdown = Some((id, popup));
        self.dropdown_anchor = rect;
        self.set_state(id, State::OPEN, true);
        if self.focus_visible {
            self.set_focus(chosen);
        }
    }

    /// Close the open dropdown, if any, returning focus to its face.
    pub fn close_dropdown(&mut self) {
        if let Some((owner, popup)) = self.open_dropdown.take() {
            let had_focus = self
                .focus()
                .and_then(|id| self.idx(id))
                .zip(self.idx(popup))
                .is_some_and(|(focus, popup)| self.is_within(focus, popup));
            self.remove(popup);
            if owner == popup {
                // A menu has no face: focus goes back to whatever had
                // it when the menu opened.
                let back = self.menu_return.take().filter(|id| self.is_live(*id));
                if had_focus || self.focus().is_none() {
                    self.set_focus(back);
                }
            } else {
                self.set_state(owner, State::OPEN, false);
                if had_focus {
                    self.set_focus(Some(owner));
                }
            }
        }
    }

    /// A press outside the open popup closes it.
    pub(crate) fn popup_press(&mut self, hit: Option<u32>) {
        let Some((owner, popup)) = self.open_dropdown else {
            return;
        };
        let inside = hit.is_some_and(|hit| {
            self.idx(popup)
                .is_some_and(|popup| self.is_within(hit, popup))
                || self
                    .idx(owner)
                    .is_some_and(|owner| self.is_within(hit, owner))
        });
        if !inside {
            self.close_dropdown();
        }
    }

    // ----- text input -------------------------------------------------

    /// Note where the pointer is over a text field; the caret is placed
    /// on the next update, when metrics are at hand.
    pub(crate) fn text_pointer(&mut self, id: ElementId, extend: bool) {
        let Some(rect) = self.rect(id) else {
            return;
        };
        let pointer = self.pointer.0;
        if let Some(el) = self.el_mut(id) {
            let left = rect.x + el.c_layout.padding.left;
            if let Widget::TextInput(state) = &mut el.widget {
                let x = pointer - left + state.scroll;
                if extend {
                    state.pending_drag = Some(x);
                } else {
                    state.pending_press = Some(x);
                    state.pending_drag = None;
                }
            }
        }
    }

    pub(crate) fn text_focus_changed(&mut self, old: Option<ElementId>, new: Option<ElementId>) {
        if let Some(el) = old.and_then(|id| self.el_mut(id))
            && let Widget::TextInput(state) = &mut el.widget
        {
            state.anchor = state.caret;
        }
        if let Some(el) = new.and_then(|id| self.el_mut(id))
            && let Widget::TextInput(state) = &mut el.widget
        {
            state.blink = Fixed::ZERO;
        }
    }

    /// Replace the selection of the focused field with `insert`.
    fn text_replace(&mut self, insert: &str) -> bool {
        let Some(id) = self.focus() else {
            return false;
        };
        let Some(index) = self.idx(id) else {
            return false;
        };
        let el = &mut self.els[index as usize];
        let Widget::TextInput(state) = &mut el.widget else {
            return false;
        };
        let Some(content) = &mut el.text else {
            return false;
        };
        let text = &mut content.plain;
        let total = u32::try_from(text.len()).unwrap_or(u32::MAX);
        let start = state.caret.min(state.anchor).min(total) as usize;
        let end = state.caret.max(state.anchor).min(total) as usize;
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            return false;
        }
        // Control characters never enter a one-line field.
        let mut clean: String = insert.chars().filter(|ch| !ch.is_control()).collect();
        if state.max_chars > 0 {
            let kept = text.chars().count() - text[start..end].chars().count();
            let room = (state.max_chars as usize).saturating_sub(kept);
            clean = clean.chars().take(room).collect();
        }
        if start == end && clean.is_empty() {
            return true;
        }
        text.replace_range(start..end, &clean);
        let caret = u32::try_from(start + clean.len()).unwrap_or(u32::MAX);
        state.caret = caret;
        state.anchor = caret;
        state.blink = Fixed::ZERO;
        let value = Value::Text(text.clone());
        self.layout_dirty = true;
        self.changed(id, value);
        true
    }

    pub(crate) fn text_typed(&mut self, ch: char) {
        if !ch.is_control() {
            let mut buffer = [0u8; 4];
            self.text_replace(ch.encode_utf8(&mut buffer));
        }
    }

    pub(crate) fn text_pasted(&mut self, text: &str) {
        self.text_replace(text);
    }

    /// Let the focused text field take a key. Answers whether it did.
    pub(crate) fn text_key(&mut self, key: Key, mods: Mods) -> bool {
        let Some(id) = self.focus() else {
            return false;
        };
        let Some(index) = self.idx(id) else {
            return false;
        };
        let el = &mut self.els[index as usize];
        let Widget::TextInput(state) = &mut el.widget else {
            return false;
        };
        let Some(content) = &el.text else {
            return false;
        };
        let text = content.plain.as_str();
        let total = u32::try_from(text.len()).unwrap_or(u32::MAX);
        // The text may have been replaced under the caret: bring both
        // ends of the selection back onto character boundaries.
        let snap = |at: u32| {
            let mut at = at.min(total);
            while at > 0 && !text.is_char_boundary(at as usize) {
                at -= 1;
            }
            at
        };
        state.caret = snap(state.caret);
        state.anchor = snap(state.anchor);
        let caret = state.caret;
        // The caret steps over whole clusters: a letter with its accents,
        // a flag, a joined emoji is one press, never a fragment.
        let previous = |at: u32| super::text::previous_cluster(text, at);
        let next = |at: u32| super::text::next_cluster(text, at);
        let selection = (state.caret.min(state.anchor), state.caret.max(state.anchor));
        let has_selection = selection.0 != selection.1;

        let move_to: Option<u32> = match key {
            Key::Left => Some(if has_selection && !mods.shift {
                selection.0
            } else {
                previous(caret)
            }),
            Key::Right => Some(if has_selection && !mods.shift {
                selection.1
            } else {
                next(caret)
            }),
            Key::Home => Some(0),
            Key::End => Some(total),
            Key::A if mods.ctrl => {
                state.anchor = 0;
                state.caret = total;
                return true;
            }
            Key::C | Key::X if mods.ctrl => {
                let copied = text
                    .get(selection.0 as usize..selection.1 as usize)
                    .unwrap_or("")
                    .to_owned();
                if !copied.is_empty() {
                    self.emit(Event::Copy(copied));
                    if key == Key::X {
                        self.text_replace("");
                    }
                }
                return true;
            }
            Key::V if mods.ctrl => {
                self.emit(Event::PasteRequested(id));
                return true;
            }
            Key::Backspace | Key::Delete => {
                if !has_selection {
                    state.anchor = if key == Key::Backspace {
                        previous(caret)
                    } else {
                        next(caret)
                    };
                }
                self.text_replace("");
                return true;
            }
            Key::Enter => {
                self.record(5, id, u64::from(total));
                self.emit(Event::Submit(id));
                return true;
            }
            Key::Escape => {
                self.set_focus(None);
                return true;
            }
            // Space and letters arrive as text; up, down and tab move
            // focus as usual.
            Key::Space | Key::A | Key::C | Key::V | Key::X => return true,
            _ => return false,
        };
        if let Some(to) = move_to {
            state.caret = to;
            if !mods.shift {
                state.anchor = to;
            }
            state.blink = Fixed::ZERO;
        }
        true
    }

    // ----- tooltips ---------------------------------------------------

    pub(crate) fn hide_tooltip(&mut self) {
        if let Some(shown) = self.tooltip.shown.take() {
            self.remove(shown);
        }
        self.tooltip.timer = Fixed::ZERO;
    }

    pub(crate) fn tick_tooltip(&mut self, dt: Fixed) {
        let by_keys = self.tooltip.by_keys;
        let source = if by_keys {
            self.focus()
        } else {
            self.hovered()
        };
        let target = source
            .and_then(|id| self.idx(id))
            .and_then(|index| self.ancestor_where(index, |el| el.tooltip.is_some()))
            .map(|index| self.id_at(index));
        if target != self.tooltip.target {
            self.hide_tooltip();
            self.tooltip.target = target;
        }
        let Some(target) = target else {
            return;
        };
        if self.pressed.is_some() {
            return;
        }
        if self.tooltip.shown.is_some() {
            // Keep the plate on screen once its size is known.
            if let Some(shown) = self.tooltip.shown
                && let Some(rect) = self.el(shown).map(|el| el.rect)
            {
                let (width, height) = self.logical_size();
                let over_x = (rect.right() - (width - f(8))).max(Fixed::ZERO);
                let over_y = (rect.bottom() - (height - f(8))).max(Fixed::ZERO);
                if (over_x > Fixed::ZERO || over_y > Fixed::ZERO)
                    && rect.width > Fixed::ZERO
                    && let Some(layout) = self.layout_mut(shown)
                {
                    layout.offset.left = (layout.offset.left - over_x).max(f(8));
                    if over_y > Fixed::ZERO {
                        layout.offset.top = (layout.offset.top - rect.height - f(36)).max(f(8));
                    }
                }
            }
            return;
        }
        self.tooltip.timer += dt;
        if self.tooltip.timer < self.tooltip_delay {
            return;
        }
        let Some(text) = self.el(target).and_then(|el| el.tooltip.clone()) else {
            return;
        };
        let at = if by_keys {
            self.rect(target)
                .map_or(self.pointer, |rect| (rect.x, rect.bottom() + f(6)))
        } else {
            (self.pointer.0 + f(14), self.pointer.1 + f(20))
        };
        let layer = self.tooltip_layer;
        let origin = self
            .rect(layer)
            .map_or((Fixed::ZERO, Fixed::ZERO), |layer| (layer.x, layer.y));
        let at = (at.0 - origin.0, at.1 - origin.1);
        let plate = self.add_with(layer, class::TOOLTIP);
        if let Some(el) = self.el_mut(plate) {
            el.kind = WidgetKind::Tooltip;
            el.hit = HitMode::Pass;
            el.layout = Layout {
                offset: Edges {
                    left: at.0,
                    top: at.1,
                    ..Edges::ZERO
                },
                ignore_safe_area: true,
                ..Layout::absolute(Anchors::TOP_LEFT)
            };
        }
        self.set_text(plate, &text);
        // Not drawn until it has been measured and pulled on screen.
        self.hold_back(plate);
        self.tooltip.shown = Some(plate);
    }
}

/// A keyframed pulse between two opacities, for attention: a blinking
/// marker, a low-health bar.
#[must_use]
pub fn pulse(period: Fixed, low: Fixed) -> Animation {
    Animation::new(
        period,
        vec![
            Keyframe {
                at: Fixed::ZERO,
                props: vec![Prop::Opacity(Fixed::ONE)],
            },
            Keyframe {
                at: fx::ratio(1, 2),
                props: vec![Prop::Opacity(low)],
            },
            Keyframe {
                at: Fixed::ONE,
                props: vec![Prop::Opacity(Fixed::ONE)],
            },
        ],
    )
    .looping()
    .eased(super::Easing::InOutQuad)
}
