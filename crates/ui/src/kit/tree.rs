//! The interface: an arena of elements, their authored and resolved
//! styles, and the per-frame pipeline that turns authoring and input
//! into solved rectangles and events.

use std::collections::BTreeMap;

use renew_fixed::Fixed;

use super::fx::{self, f};
use super::input::{Capture, DragState, Event, Repeat, Repeated, TooltipState};
use super::layout::{Anchors, Display, Item, Layout, MeasureCache, Solver};
use super::style::{
    Animation, AnimationId, Look, Playing, Prop, SizeRun, State, StyleSheet, Theme, Tokens,
    Transition, Transitioning, class, text_bits,
};
use super::text::{LineBox, TextContent, TextMetrics, TextStyle, parse_markup};
use super::types::{Image, Length};
use super::widgets::{Widget, WidgetKind};
use crate::{Edges, Rect};

const NIL: u32 = u32::MAX;

/// An element's address: a slot index plus the generation the slot
/// carried when the element was created. A stale id misses everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

impl ElementId {
    /// An id that never names an element: what building under a stale
    /// parent answers.
    pub const NONE: Self = Self {
        index: u32::MAX,
        generation: 0,
    };

    /// The slot index, for diagnostics and snapshot keys.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.index
    }

    /// The generation half of the address.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

/// Whether an element takes pointer hits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HitMode {
    /// Hit when it is a widget, has a visible plate, a tooltip, or is a
    /// drag source or drop target.
    #[default]
    Auto,
    /// Never hit; the pointer falls through to what is behind. Its
    /// children are still tested.
    Pass,
    /// Always hit, even when nothing is drawn.
    Block,
}

/// How the interface maps logical pixels to physical ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleMode {
    /// One logical pixel is `scale` physical pixels, whatever the
    /// screen size.
    ConstantPixelSize {
        /// Physical pixels per logical pixel.
        scale: Fixed,
    },
    /// The layout is authored for a reference resolution and scaled to
    /// the real one.
    ScaleWithScreen {
        /// The resolution the layout was authored at.
        reference: (u32, u32),
        /// Which dimension the scale follows.
        fit: ScreenMatch,
    },
}

/// How a reference-resolution layout follows the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenMatch {
    /// Blend between matching the width (`0`) and the height (`1`),
    /// in logarithmic space so the blend is perceptually even.
    WidthOrHeight(Fixed),
    /// The smaller of the two ratios: the whole reference canvas stays
    /// on screen, with extra room on one axis.
    Expand,
    /// The larger of the two ratios: the reference canvas covers the
    /// screen and is cropped on one axis.
    Shrink,
}

/// A point in the world an element follows on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldAnchor {
    /// The world-space point: x, y, z.
    pub point: [Fixed; 3],
    /// Offset from the projected point, logical pixels.
    pub offset: (Fixed, Fixed),
    /// Keep the element on screen, at this margin from the edges, when
    /// the point is off screen or behind the view.
    pub clamp_margin: Option<Fixed>,
    /// Hide the element when the point is behind the view (ignored
    /// when clamping).
    pub hide_behind: bool,
}

impl WorldAnchor {
    /// An anchor at a world point, hidden when behind the view.
    #[must_use]
    pub const fn at(x: Fixed, y: Fixed, z: Fixed) -> Self {
        Self {
            point: [x, y, z],
            offset: (Fixed::ZERO, Fixed::ZERO),
            clamp_margin: None,
            hide_behind: true,
        }
    }
}

/// One element of the tree.
#[derive(Debug)]
pub(crate) struct Element {
    pub generation: u32,
    pub live: bool,
    pub parent: u32,
    pub children: Vec<ElementId>,
    // Authored.
    pub layout: Layout,
    pub look: Look,
    pub classes: Vec<u16>,
    pub inline: Vec<Prop>,
    pub visible: bool,
    pub enabled: bool,
    pub hit: HitMode,
    /// A part takes its parent's interaction states for styling.
    pub part: bool,
    pub state: State,
    pub text: Option<TextContent>,
    pub image: Option<Image>,
    pub custom_draw: Option<u32>,
    pub tooltip: Option<String>,
    pub kind: WidgetKind,
    pub widget: Widget,
    // Focus and navigation.
    pub focusable: bool,
    pub nav: [Option<ElementId>; 4],
    pub scope: Option<bool>,
    pub nav_order: i16,
    // Drag and drop.
    pub drag_payload: Option<u64>,
    pub drop_target: bool,
    // World anchoring.
    pub world: Option<WorldAnchor>,
    // Resolved.
    pub c_layout: Layout,
    pub c_look: Look,
    pub shown: Look,
    pub text_style: TextStyle,
    pub eff_state: State,
    pub style_dirty: bool,
    pub styled: bool,
    pub transition: Option<Transitioning>,
    pub playing: Option<Playing>,
    pub anim_size: (Option<Fixed>, Option<Fixed>),
    // Solved.
    pub rect: Rect,
    pub content: (Fixed, Fixed),
    pub lines: Vec<LineBox>,
    pub scratch_lines: Vec<LineBox>,
    pub text_offset: Fixed,
    /// The factor fitted text was shrunk by; one when it fits as set.
    pub text_fit: Fixed,
    pub cache: MeasureCache,
    /// Whether this element or anything under it wraps text or lines,
    /// and so cares how much width is available.
    pub subtree_wraps: bool,
    /// Content displacement of a scrolling container.
    pub scroll: (Fixed, Fixed),
    /// Draw-time displacement of this element and its subtree.
    pub shift: (Fixed, Fixed),
    /// Hidden by a world anchor behind the view.
    pub culled: bool,
    /// Left out by its grid: it did not fit the grid's rows, so it has
    /// no place this solve and is neither drawn nor hit.
    pub overflowed: bool,
    /// Updates left before the element is first drawn: a recycled list
    /// row or a new tooltip waits for a layout that has its content.
    pub settle: u8,
    // Virtual lists: (columns, item width, item height, gap) on the
    // list, the bound index on a slot.
    pub virtual_content: Option<(u32, Option<Fixed>, Fixed, Fixed)>,
    pub virtual_count: u32,
    pub virtual_index: Option<u32>,
}

impl Element {
    fn fresh(generation: u32) -> Self {
        Self {
            generation,
            live: false,
            parent: NIL,
            children: Vec::new(),
            layout: Layout::default(),
            look: Look::default(),
            classes: Vec::new(),
            inline: Vec::new(),
            visible: true,
            enabled: true,
            hit: HitMode::Auto,
            part: false,
            state: State::NONE,
            text: None,
            image: None,
            custom_draw: None,
            tooltip: None,
            kind: WidgetKind::None,
            widget: Widget::None,
            focusable: false,
            nav: [None; 4],
            scope: None,
            nav_order: 0,
            drag_payload: None,
            drop_target: false,
            world: None,
            c_layout: Layout::default(),
            c_look: Look::default(),
            shown: Look::default(),
            text_style: TextStyle::default(),
            eff_state: State::NONE,
            style_dirty: true,
            styled: false,
            transition: None,
            playing: None,
            anim_size: (None, None),
            rect: Rect::default(),
            content: (Fixed::ZERO, Fixed::ZERO),
            lines: Vec::new(),
            scratch_lines: Vec::new(),
            text_offset: Fixed::ZERO,
            text_fit: Fixed::ONE,
            cache: MeasureCache::default(),
            subtree_wraps: false,
            scroll: (Fixed::ZERO, Fixed::ZERO),
            shift: (Fixed::ZERO, Fixed::ZERO),
            culled: false,
            overflowed: false,
            settle: 0,
            virtual_content: None,
            virtual_count: 0,
            virtual_index: None,
        }
    }

    /// Whether the element takes part in layout, drawing and input.
    pub(crate) fn shown_at_all(&self) -> bool {
        self.visible && !self.culled && !self.overflowed && self.c_layout.display != Display::None
    }
}

/// A compiled sheet rule: class id, state masks, and a range of the
/// flat property list.
#[derive(Clone, Copy, Debug)]
struct CompiledRule {
    class: u16,
    on: State,
    off: State,
    start: u32,
    end: u32,
}

const ANY_CLASS: u16 = u16::MAX;

/// A modal on the stack.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModalEntry {
    pub backdrop: ElementId,
    pub panel: ElementId,
    pub previous_focus: Option<ElementId>,
}

/// One UI: an element tree, its styles, its input and focus state, its
/// running animations, and its queue of events for the game.
///
/// The interface never reads a clock or a device. The caller feeds it
/// input with [`Self::input`], steps it with [`Self::update`], drains
/// [`Self::drain_events`], and draws what [`Self::draw`] lists.
#[derive(Debug)]
pub struct Interface {
    pub(crate) els: Vec<Element>,
    free: Vec<u32>,
    names: BTreeMap<String, ElementId>,
    class_names: Vec<String>,
    rules: Vec<CompiledRule>,
    rule_props: Vec<Prop>,
    /// The game's own rules, applied over the theme's.
    sheet: StyleSheet,
    /// The rules of the current theme.
    theme_sheet: StyleSheet,
    pub(crate) tokens: Tokens,
    pub(crate) animations: Vec<Animation>,
    free_animations: Vec<u32>,
    /// The game's scroll bar style, when it set one; otherwise the
    /// theme's.
    pub(crate) scrollbar: Option<super::widgets::ScrollbarStyle>,
    /// Elements with a running transition or animation.
    active: Vec<u32>,
    scratch_layout: Layout,
    scratch_layout_b: Layout,
    scratch_text: String,
    scratch_spans: Vec<super::text::Span>,
    pub(crate) scratch_format: String,
    /// Reusable lists for navigation and virtual lists, so neither
    /// allocates once warm.
    pub(crate) scratch_indices: Vec<u32>,
    pub(crate) scratch_ids: Vec<ElementId>,
    pub(crate) scratch_spare: Vec<ElementId>,
    pub(crate) scratch_flags: Vec<bool>,
    /// Where the focused element last was on screen: where navigation
    /// carries on from when the focused element is removed.
    pub(crate) last_focus_rect: Option<Rect>,
    /// What had focus when a popup menu opened.
    pub(crate) menu_return: Option<ElementId>,
    /// Where the open dropdown's face was when it opened.
    pub(crate) dropdown_anchor: Rect,
    /// The focused element must be scrolled into view after the next
    /// solve: it took focus before it had a place.
    pub(crate) reveal_pending: bool,
    /// Elements being held back from drawing.
    pub(crate) settling: Vec<ElementId>,
    pub(crate) tooltip_delay: Fixed,
    walk: Vec<(u32, bool)>,
    // Screen.
    pub(crate) physical: (u32, u32),
    scale_mode: ScaleMode,
    dpi: Fixed,
    pub(crate) text_scale: Fixed,
    safe_physical: Edges,
    pub(crate) scale: Fixed,
    /// Logical per physical as a fraction, kept unreduced so whole
    /// ratios (a 720p screen under a 1080p reference) convert exactly.
    logical_ratio: (Fixed, Fixed),
    pub(crate) layout_dirty: bool,
    pub(crate) style_dirty: bool,
    pub(crate) reduced_motion: bool,
    solve_generation: u32,
    solve_measures: u32,
    pool: Vec<Vec<Item>>,
    // Layers above the user root.
    pub(crate) user_root: ElementId,
    pub(crate) popup_layer: ElementId,
    pub(crate) modal_layer: ElementId,
    pub(crate) toast_layer: ElementId,
    pub(crate) tooltip_layer: ElementId,
    // Interaction.
    pub(crate) pointer: (Fixed, Fixed),
    pub(crate) pointer_seen: bool,
    pub(crate) hover_chain: Vec<ElementId>,
    pub(crate) pressed: Option<ElementId>,
    pub(crate) focus: Option<ElementId>,
    pub(crate) focus_visible: bool,
    pub(crate) capture: Capture,
    pub(crate) drag: Option<DragState>,
    pub(crate) repeat: Option<Repeat>,
    pub(crate) repeat_delay: Fixed,
    pub(crate) repeat_interval: Fixed,
    pub(crate) events: Vec<Event>,
    pub(crate) modals: Vec<ModalEntry>,
    pub(crate) toasts: Vec<(ElementId, Fixed)>,
    pub(crate) tooltip: TooltipState,
    pub(crate) scrollers: Vec<ElementId>,
    pub(crate) holds: Vec<ElementId>,
    pub(crate) anchored: Vec<ElementId>,
    pub(crate) view_projection: [Fixed; 16],
    pub(crate) time: Fixed,
    pub(crate) last_device: super::input::InputDevice,
    /// The open dropdown: its face and its popup.
    pub(crate) open_dropdown: Option<(ElementId, ElementId)>,
    /// Prompt glyphs that follow the device: element, key cap text,
    /// gamepad glyph text.
    pub(crate) prompts: Vec<(ElementId, String, String)>,
    pub(crate) submit_held: bool,
    // Data.
    pub(crate) data: BTreeMap<String, (super::bind::Value, bool)>,
    pub(crate) bindings: Vec<super::bind::Binding>,
    pub(crate) changed_keys: Vec<String>,
    pub(crate) localize_pending: bool,
    pub(crate) decisions: u64,
}

impl Default for Interface {
    fn default() -> Self {
        Self::new()
    }
}

impl Interface {
    /// An empty interface: a root that fills the screen's safe area,
    /// the dark theme, a 1280 by 720 viewport at one physical pixel
    /// per logical pixel.
    #[must_use]
    pub fn new() -> Self {
        let theme = Theme::dark();
        let placeholder = ElementId {
            index: 0,
            generation: 0,
        };
        let mut ui = Self {
            els: Vec::new(),
            free: Vec::new(),
            names: BTreeMap::new(),
            class_names: Vec::new(),
            rules: Vec::new(),
            rule_props: Vec::new(),
            sheet: StyleSheet::new(),
            theme_sheet: StyleSheet::new(),
            tokens: theme.tokens,
            animations: Vec::new(),
            free_animations: Vec::new(),
            scrollbar: None,
            active: Vec::new(),
            scratch_layout: Layout::default(),
            scratch_layout_b: Layout::default(),
            scratch_text: String::new(),
            scratch_spans: Vec::new(),
            scratch_format: String::new(),
            scratch_indices: Vec::new(),
            scratch_ids: Vec::new(),
            scratch_spare: Vec::new(),
            scratch_flags: Vec::new(),
            last_focus_rect: None,
            menu_return: None,
            dropdown_anchor: Rect::default(),
            reveal_pending: false,
            settling: Vec::new(),
            tooltip_delay: fx::ratio(1, 2),
            walk: Vec::new(),
            physical: (1280, 720),
            scale_mode: ScaleMode::ConstantPixelSize { scale: Fixed::ONE },
            dpi: Fixed::ONE,
            text_scale: Fixed::ONE,
            safe_physical: Edges::ZERO,
            scale: Fixed::ONE,
            logical_ratio: (Fixed::ONE, Fixed::ONE),
            layout_dirty: true,
            style_dirty: true,
            reduced_motion: false,
            solve_generation: 0,
            solve_measures: 0,
            pool: Vec::new(),
            user_root: placeholder,
            popup_layer: placeholder,
            modal_layer: placeholder,
            toast_layer: placeholder,
            tooltip_layer: placeholder,
            pointer: (Fixed::ZERO, Fixed::ZERO),
            pointer_seen: false,
            hover_chain: Vec::new(),
            pressed: None,
            focus: None,
            // Focus the game sets before any input shows its ring: the
            // first screen of a pad-driven game must show where it is.
            focus_visible: true,
            capture: Capture::None,
            drag: None,
            repeat: None,
            repeat_delay: fx::ratio(2, 5),
            repeat_interval: fx::ratio(1, 12),
            events: Vec::new(),
            modals: Vec::new(),
            toasts: Vec::new(),
            tooltip: TooltipState::default(),
            scrollers: Vec::new(),
            holds: Vec::new(),
            anchored: Vec::new(),
            view_projection: [Fixed::ZERO; 16],
            time: Fixed::ZERO,
            last_device: super::input::InputDevice::Pointer,
            open_dropdown: None,
            prompts: Vec::new(),
            submit_held: false,
            data: BTreeMap::new(),
            bindings: Vec::new(),
            changed_keys: Vec::new(),
            localize_pending: false,
            decisions: 0,
        };
        // Slot zero is the screen; the user root and the overlay layers
        // are its absolute children, stacked by z-index.
        let mut screen = Element::fresh(1);
        screen.live = true;
        screen.hit = HitMode::Pass;
        ui.els.push(screen);
        let screen_id = ElementId {
            index: 0,
            generation: 1,
        };
        let layer = |ui: &mut Self, z: i16| {
            let id = ui.add(screen_id);
            if let Some(el) = ui.el_mut(id) {
                el.layout = Layout {
                    z_index: z,
                    ..Layout::absolute(Anchors::STRETCH)
                };
                el.hit = HitMode::Pass;
            }
            id
        };
        ui.user_root = layer(&mut ui, 0);
        ui.modal_layer = layer(&mut ui, 100);
        ui.popup_layer = layer(&mut ui, 200);
        ui.toast_layer = layer(&mut ui, 300);
        ui.tooltip_layer = layer(&mut ui, 400);
        let root = ui.user_root;
        ui.add_class(root, class::ROOT);
        // A modal's dim covers the whole screen, unsafe margins included.
        let modal_layer = ui.modal_layer;
        if let Some(el) = ui.el_mut(modal_layer) {
            el.layout.ignore_safe_area = true;
        }
        let toast_layer = ui.toast_layer;
        if let Some(el) = ui.el_mut(toast_layer) {
            el.layout.axis = super::Axis::Column;
            el.layout.align = super::AlignItems::End;
            el.layout.justify = super::Justify::Start;
            el.layout.gap = f(8);
            el.layout.padding = Edges::all(f(24));
        }
        ui.set_theme(&theme);
        ui
    }

    // ----- addressing -------------------------------------------------

    pub(crate) fn idx(&self, id: ElementId) -> Option<u32> {
        let el = self.els.get(id.index as usize)?;
        (el.live && el.generation == id.generation).then_some(id.index)
    }

    pub(crate) fn el(&self, id: ElementId) -> Option<&Element> {
        self.idx(id).map(|index| &self.els[index as usize])
    }

    pub(crate) fn el_mut(&mut self, id: ElementId) -> Option<&mut Element> {
        self.idx(id).map(|index| &mut self.els[index as usize])
    }

    pub(crate) fn id_at(&self, index: u32) -> ElementId {
        ElementId {
            index,
            generation: self.els[index as usize].generation,
        }
    }

    /// The root every game element hangs from. It fills the safe area.
    #[must_use]
    pub fn root(&self) -> ElementId {
        self.user_root
    }

    /// Whether `id` still names a live element.
    #[must_use]
    pub fn is_live(&self, id: ElementId) -> bool {
        self.idx(id).is_some()
    }

    /// How many elements are live, internal layers included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.els.len() - self.free.len()
    }

    /// Whether only the built-in layers exist.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() <= 6
    }

    // ----- tree -------------------------------------------------------

    /// Append a new plain element as `parent`'s last child.
    ///
    /// A stale parent is a miss, like every other use of a stale id:
    /// nothing is built and [`ElementId::NONE`] is answered, on which
    /// every later call misses too. A handler that runs after its
    /// screen was removed therefore builds nothing, anywhere.
    pub fn add(&mut self, parent: ElementId) -> ElementId {
        let Some(parent_index) = self.idx(parent) else {
            return ElementId::NONE;
        };
        let index = if let Some(index) = self.free.pop() {
            let generation = self.els[index as usize].generation;
            self.els[index as usize] = Element::fresh(generation);
            index
        } else {
            self.els.push(Element::fresh(1));
            u32::try_from(self.els.len() - 1).unwrap_or(NIL)
        };
        let el = &mut self.els[index as usize];
        el.live = true;
        el.parent = parent_index;
        let id = ElementId {
            index,
            generation: el.generation,
        };
        self.els[parent_index as usize].children.push(id);
        self.layout_dirty = true;
        self.style_dirty = true;
        id
    }

    /// Append a new element carrying `class`.
    pub fn add_with(&mut self, parent: ElementId, class: &str) -> ElementId {
        let id = self.add(parent);
        self.add_class(id, class);
        id
    }

    /// Append a new element with a layout.
    pub fn add_layout(&mut self, parent: ElementId, layout: Layout) -> ElementId {
        let id = self.add(parent);
        if let Some(el) = self.el_mut(id) {
            el.layout = layout;
        }
        id
    }

    /// Remove `id` and its whole subtree. Answers whether anything was
    /// removed; the root and the built-in layers are not removable.
    pub fn remove(&mut self, id: ElementId) -> bool {
        let Some(index) = self.idx(id) else {
            return false;
        };
        if index <= self.tooltip_layer.index {
            return false;
        }
        // A modal's plate and its backdrop go together: removing either
        // closes the modal, and every modal opened above it.
        if let Some(modal) = self
            .modals
            .iter()
            .find(|modal| modal.panel == id || modal.backdrop == id)
        {
            let panel = modal.panel;
            self.close_modal(panel);
            return true;
        }
        // Focus inside what is being removed is given up out loud, and
        // where it was is kept for the next direction press — even when
        // no update has run since focus arrived there.
        if let Some(focus) = self.focus().and_then(|focus| self.idx(focus))
            && self.is_within(focus, index)
        {
            let place = self.screen_rect(focus);
            if place.width > Fixed::ZERO || place.height > Fixed::ZERO {
                self.last_focus_rect = Some(place);
            }
            self.set_focus(None);
        }
        let parent = self.els[index as usize].parent;
        if parent != NIL {
            self.els[parent as usize]
                .children
                .retain(|child| *child != id);
        }
        let mut pending = vec![index];
        while let Some(at) = pending.pop() {
            let el = &mut self.els[at as usize];
            for child in el.children.drain(..) {
                pending.push(child.index);
            }
            el.live = false;
            el.generation = el.generation.wrapping_add(1).max(1);
            el.widget = Widget::None;
            el.text = None;
            self.free.push(at);
        }
        self.names.retain(|_, named| {
            self.els
                .get(named.index as usize)
                .is_some_and(|el| el.live && el.generation == named.generation)
        });
        self.bindings.retain(|binding| {
            self.els
                .get(binding.element.index as usize)
                .is_some_and(|el| el.live && el.generation == binding.element.generation)
        });
        self.layout_dirty = true;
        true
    }

    /// Remove every child of `id`.
    pub fn clear_children(&mut self, id: ElementId) {
        let Some(el) = self.el(id) else {
            return;
        };
        let children = el.children.clone();
        for child in children {
            self.remove(child);
        }
    }

    /// The parent of `id`; `None` for stale ids and for the root's own
    /// internal parent.
    #[must_use]
    pub fn parent(&self, id: ElementId) -> Option<ElementId> {
        let index = self.idx(id)?;
        let parent = self.els[index as usize].parent;
        (parent != NIL && parent != 0).then(|| self.id_at(parent))
    }

    /// The children of `id`, in document order. Empty for stale ids.
    #[must_use]
    pub fn children(&self, id: ElementId) -> &[ElementId] {
        self.el(id).map_or(&[], |el| el.children.as_slice())
    }

    /// Move `id` to the end of its parent's children: on top of its
    /// siblings at the same z-index.
    pub fn bring_to_front(&mut self, id: ElementId) {
        let Some(index) = self.idx(id) else {
            return;
        };
        let parent = self.els[index as usize].parent;
        if parent == NIL {
            return;
        }
        let children = &mut self.els[parent as usize].children;
        if children.last() != Some(&id) {
            children.retain(|child| *child != id);
            children.push(id);
            self.layout_dirty = true;
        }
    }

    /// Give `id` a name it can be found by. A name moves to the newest
    /// element given it.
    pub fn set_name(&mut self, id: ElementId, name: &str) {
        if self.is_live(id) {
            self.names.insert(name.to_owned(), id);
        }
    }

    /// The live element last given `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<ElementId> {
        self.names.get(name).copied().filter(|id| self.is_live(*id))
    }

    // ----- authoring --------------------------------------------------

    /// The element's base layout, for editing. Marks layout stale.
    pub fn layout_mut(&mut self, id: ElementId) -> Option<&mut Layout> {
        let index = self.idx(id)?;
        self.layout_dirty = true;
        self.style_dirty = true;
        let el = &mut self.els[index as usize];
        el.style_dirty = true;
        Some(&mut el.layout)
    }

    /// The element's base layout.
    #[must_use]
    pub fn layout(&self, id: ElementId) -> Option<&Layout> {
        self.el(id).map(|el| &el.layout)
    }

    /// Replace the element's base layout.
    pub fn set_layout(&mut self, id: ElementId, layout: Layout) {
        if let Some(slot) = self.layout_mut(id) {
            *slot = layout;
        }
    }

    /// The element's base look, for editing. Sheet rules and inline
    /// overrides apply over it.
    ///
    /// A base text colour, size, face or weight equal to the default
    /// counts as unset and inherits from the parent; to pin one of
    /// those to its default value, set it as an inline property.
    pub fn look_mut(&mut self, id: ElementId) -> Option<&mut Look> {
        let index = self.idx(id)?;
        self.style_dirty = true;
        let el = &mut self.els[index as usize];
        el.style_dirty = true;
        Some(&mut el.look)
    }

    /// The look the element currently shows, transitions included.
    #[must_use]
    pub fn shown_look(&self, id: ElementId) -> Option<&Look> {
        self.el(id).map(|el| &el.shown)
    }

    /// Replace the element's inline overrides: properties applied after
    /// every sheet rule.
    pub fn set_props(&mut self, id: ElementId, props: &[Prop]) {
        if let Some(el) = self.el_mut(id) {
            el.inline.clear();
            el.inline.extend_from_slice(props);
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Add one inline override, replacing an earlier one of the same
    /// kind.
    pub fn set_prop(&mut self, id: ElementId, prop: Prop) {
        if let Some(el) = self.el_mut(id) {
            el.inline
                .retain(|old| core::mem::discriminant(old) != core::mem::discriminant(&prop));
            el.inline.push(prop);
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    fn class_id(&mut self, class: &str) -> u16 {
        if let Some(at) = self.class_names.iter().position(|name| name == class) {
            return u16::try_from(at).unwrap_or(ANY_CLASS - 1);
        }
        self.class_names.push(class.to_owned());
        u16::try_from(self.class_names.len() - 1).unwrap_or(ANY_CLASS - 1)
    }

    /// Give the element a class. Rules selecting it start applying.
    pub fn add_class(&mut self, id: ElementId, class: &str) {
        let class = self.class_id(class);
        if let Some(el) = self.el_mut(id)
            && !el.classes.contains(&class)
        {
            el.classes.push(class);
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Take a class away.
    pub fn remove_class(&mut self, id: ElementId, class: &str) {
        let class = self.class_id(class);
        if let Some(el) = self.el_mut(id)
            && el.classes.contains(&class)
        {
            el.classes.retain(|own| *own != class);
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Whether the element carries `class`.
    #[must_use]
    pub fn has_class(&self, id: ElementId, class: &str) -> bool {
        let Some(at) = self.class_names.iter().position(|name| name == class) else {
            return false;
        };
        self.el(id)
            .is_some_and(|el| el.classes.contains(&u16::try_from(at).unwrap_or(ANY_CLASS)))
    }

    /// Set the element's text from inline markup (`[b]`, `[color=#..]`,
    /// `[size=N]`, `[[` for a bracket). Setting the text an element
    /// already shows costs a parse and nothing else: no layout, no
    /// allocation.
    pub fn set_text(&mut self, id: ElementId, text: &str) {
        let Some(index) = self.idx(id) else {
            return;
        };
        let el = &mut self.els[index as usize];
        let content = el.text.get_or_insert_with(TextContent::default);
        // Parse into the spare buffer and swap, so the old text is at
        // hand to compare with and both buffers keep their capacity.
        let mut before = core::mem::take(&mut self.scratch_text);
        core::mem::swap(&mut before, &mut content.plain);
        let mut spans_before = core::mem::take(&mut self.scratch_spans);
        core::mem::swap(&mut spans_before, &mut content.spans);
        parse_markup(text, &mut content.plain, &mut content.spans);
        content.key = None;
        // Markup alone can change the size of the text: a new `[size]`
        // around the same letters needs a new layout too.
        if before != content.plain || spans_before != content.spans {
            self.layout_dirty = true;
        }
        self.scratch_text = before;
        self.scratch_spans = spans_before;
    }

    /// Set the element's text verbatim, with no markup parsing.
    pub fn set_plain_text(&mut self, id: ElementId, text: &str) {
        let Some(index) = self.idx(id) else {
            return;
        };
        let el = &mut self.els[index as usize];
        let content = el.text.get_or_insert_with(TextContent::default);
        if content.plain != text || !content.spans.is_empty() {
            content.plain.clear();
            content.plain.push_str(text);
            content.spans.clear();
            self.layout_dirty = true;
        }
        content.key = None;
    }

    /// Set the element's text from a localisation key. The key itself
    /// shows until [`Self::localize`] resolves it.
    pub fn set_text_key(&mut self, id: ElementId, key: &str) {
        self.set_text(id, key);
        if let Some(el) = self.el_mut(id)
            && let Some(content) = &mut el.text
        {
            content.key = Some(key.to_owned());
            self.localize_pending = true;
        }
    }

    /// The element's text with markup removed.
    #[must_use]
    pub fn text(&self, id: ElementId) -> Option<&str> {
        self.el(id)?
            .text
            .as_ref()
            .map(|content| content.plain.as_str())
    }

    /// Show only the first `characters` of the element's text, for a
    /// typewriter reveal; `None` shows all of it. Layout is unaffected.
    pub fn set_text_reveal(&mut self, id: ElementId, characters: Option<u32>) {
        if let Some(el) = self.el_mut(id)
            && let Some(content) = &mut el.text
        {
            content.reveal = characters;
        }
    }

    /// Show or hide the element. A hidden element takes no space, draws
    /// nothing and takes no input.
    pub fn set_visible(&mut self, id: ElementId, visible: bool) {
        if let Some(el) = self.el_mut(id)
            && el.visible != visible
        {
            el.visible = visible;
            self.layout_dirty = true;
        }
    }

    /// Whether the element was last set visible.
    #[must_use]
    pub fn is_visible(&self, id: ElementId) -> bool {
        self.el(id).is_some_and(|el| el.visible)
    }

    /// Enable or disable the element and everything under it. Disabled
    /// elements take no input or focus and match the `DISABLED` state.
    pub fn set_enabled(&mut self, id: ElementId, enabled: bool) {
        if let Some(el) = self.el_mut(id)
            && el.enabled != enabled
        {
            el.enabled = enabled;
            el.style_dirty = true;
            self.style_dirty = true;
            // Focus under what was just disabled moves on at once, to
            // the nearest element that can take it.
            if !enabled
                && let Some(focus) = self.focus().and_then(|focus| self.idx(focus))
                && let Some(index) = self.idx(id)
                && self.is_within(focus, index)
            {
                self.validate_held();
            }
        }
    }

    /// Whether the element and all its ancestors are enabled.
    #[must_use]
    pub fn is_enabled(&self, id: ElementId) -> bool {
        let Some(mut index) = self.idx(id) else {
            return false;
        };
        loop {
            let el = &self.els[index as usize];
            if !el.enabled {
                return false;
            }
            if el.parent == NIL {
                return true;
            }
            index = el.parent;
        }
    }

    /// Give the element an image, or take it away.
    pub fn set_image(&mut self, id: ElementId, image: Option<Image>) {
        if let Some(el) = self.el_mut(id) {
            let resize = el.image.map(|old| old.size) != image.map(|new| new.size);
            el.image = image;
            if resize {
                self.layout_dirty = true;
            }
        }
    }

    /// The element's image, for editing its tint or fill amount.
    pub fn image_mut(&mut self, id: ElementId) -> Option<&mut Image> {
        self.el_mut(id)?.image.as_mut()
    }

    /// Set how the element takes pointer hits.
    pub fn set_hit_mode(&mut self, id: ElementId, mode: HitMode) {
        if let Some(el) = self.el_mut(id) {
            el.hit = mode;
        }
    }

    /// Mark the element as a part of its parent widget: it matches its
    /// parent's hover, pressed, focused, checked, selected, open and
    /// disabled states in style rules.
    pub fn set_part(&mut self, id: ElementId, part: bool) {
        if let Some(el) = self.el_mut(id) {
            el.part = part;
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Ask the renderer to draw something of the game's own inside the
    /// element's box: the draw list carries a custom command with `tag`
    /// and the box, in paint order and under the element's clip.
    pub fn set_custom_draw(&mut self, id: ElementId, tag: Option<u32>) {
        if let Some(el) = self.el_mut(id) {
            el.custom_draw = tag;
        }
    }

    /// Set or clear one interaction state bit by hand: `SELECTED` on a
    /// row the game chose, `CHECKED` on a pip.
    pub fn set_state(&mut self, id: ElementId, state: State, on: bool) {
        if let Some(el) = self.el_mut(id) {
            let next = el.state.set(state, on);
            if next != el.state {
                el.state = next;
                el.style_dirty = true;
                self.style_dirty = true;
            }
        }
    }

    /// The element's own state bits (inherited `DISABLED` and part
    /// states excluded).
    #[must_use]
    pub fn state(&self, id: ElementId) -> State {
        self.el(id).map_or(State::NONE, |el| el.state)
    }

    // ----- styles -----------------------------------------------------

    /// Replace the game's own style sheet: the rules applied over the
    /// theme's. Every element is restyled; transitions run from what is
    /// on screen to the new answer. The theme's rules are untouched, and
    /// a later [`Self::set_theme`] leaves these in place.
    pub fn set_style_sheet(&mut self, sheet: StyleSheet) {
        self.sheet = sheet;
        self.compile_sheet();
    }

    /// Append rules to the game's own style sheet, after its own.
    pub fn add_style_sheet(&mut self, sheet: &StyleSheet) {
        self.sheet.extend(sheet);
        self.compile_sheet();
    }

    /// Adopt a theme: its tokens, and its sheet for every built-in
    /// class. Only the theme's rules are replaced: the game's own sheet
    /// ([`Self::set_style_sheet`], [`Self::add_style_sheet`]) stays and
    /// keeps applying over the new theme.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.tokens = theme.tokens;
        self.theme_sheet = theme.sheet();
        self.compile_sheet();
    }

    /// The tokens of the current theme.
    #[must_use]
    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }

    /// Compile the theme's rules, then the game's, into one list ordered
    /// by specificity. Equal specificity keeps that order, so a game
    /// rule wins over a theme rule of the same weight.
    fn compile_sheet(&mut self) {
        self.rules.clear();
        self.rule_props.clear();
        let theme = core::mem::take(&mut self.theme_sheet);
        let game = core::mem::take(&mut self.sheet);
        let mut order: Vec<(u16, usize)> = theme
            .rules
            .iter()
            .chain(game.rules.iter())
            .enumerate()
            .map(|(at, rule)| (rule.selector.specificity(), at))
            .collect();
        order.sort_unstable();
        for (_, at) in order {
            let rule = if at < theme.rules.len() {
                &theme.rules[at]
            } else {
                &game.rules[at - theme.rules.len()]
            };
            let class = rule
                .selector
                .class
                .as_deref()
                .map_or(ANY_CLASS, |name| self.class_id(name));
            let start = u32::try_from(self.rule_props.len()).unwrap_or(0);
            self.rule_props.extend_from_slice(&rule.props);
            self.rules.push(CompiledRule {
                class,
                on: rule.selector.on,
                off: rule.selector.off,
                start,
                end: start + u32::try_from(rule.props.len()).unwrap_or(0),
            });
        }
        self.theme_sheet = theme;
        self.sheet = game;
        for el in &mut self.els {
            el.style_dirty = true;
        }
        self.style_dirty = true;
    }

    /// Register a keyframed animation. A slot freed by
    /// [`Self::remove_animation`] is used again.
    pub fn add_animation(&mut self, animation: Animation) -> AnimationId {
        if let Some(at) = self.free_animations.pop() {
            self.animations[at as usize] = animation;
            return AnimationId(at);
        }
        self.animations.push(animation);
        AnimationId(u32::try_from(self.animations.len() - 1).unwrap_or(0))
    }

    /// Forget a registered animation. Elements playing it stop and
    /// return to their resolved style; the id must not be used again
    /// (it may come to name a later animation).
    pub fn remove_animation(&mut self, animation: AnimationId) {
        let Some(slot) = self.animations.get_mut(animation.0 as usize) else {
            return;
        };
        if self.free_animations.contains(&animation.0) {
            return;
        }
        *slot = Animation::new(Fixed::ZERO, Vec::new());
        self.free_animations.push(animation.0);
        for index in 0..self.els.len() {
            let el = &mut self.els[index];
            if el.live
                && el
                    .playing
                    .is_some_and(|playing| playing.animation == animation)
            {
                el.playing = None;
                el.shown = el.c_look;
                el.anim_size = (None, None);
                self.layout_dirty = true;
            }
        }
    }

    /// Start `animation` on the element from its beginning.
    pub fn play(&mut self, id: ElementId, animation: AnimationId) {
        let Some(index) = self.idx(id) else {
            return;
        };
        self.els[index as usize].playing = Some(Playing {
            animation,
            elapsed: Fixed::ZERO,
        });
        if !self.active.contains(&index) {
            self.active.push(index);
        }
    }

    /// Stop the element's animation; it returns to its resolved style.
    pub fn stop(&mut self, id: ElementId) {
        if let Some(el) = self.el_mut(id) {
            el.playing = None;
            el.shown = el.c_look;
            el.anim_size = (None, None);
            self.layout_dirty = true;
        }
    }

    /// Whether the element has a running animation or transition.
    #[must_use]
    pub fn is_animating(&self, id: ElementId) -> bool {
        self.el(id)
            .is_some_and(|el| el.playing.is_some() || el.transition.is_some())
    }

    /// Turn transitions and animations into cuts: every change lands at
    /// its end state at once.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }

    // ----- screen -----------------------------------------------------

    /// Set the size of the surface in physical pixels.
    pub fn set_viewport(&mut self, physical_width: u32, physical_height: u32) {
        if self.physical != (physical_width, physical_height) {
            self.physical = (physical_width, physical_height);
            self.rescale();
        }
    }

    /// Set how logical pixels map to physical ones.
    pub fn set_scale_mode(&mut self, mode: ScaleMode) {
        self.scale_mode = mode;
        self.rescale();
    }

    /// Set the display's scale factor, multiplied into every mode.
    pub fn set_dpi_scale(&mut self, scale: Fixed) {
        self.dpi = scale.max(fx::ratio(1, 8));
        self.rescale();
    }

    /// Set the accessibility text scale: every font size is multiplied
    /// by it and layout follows.
    pub fn set_text_scale(&mut self, scale: Fixed) {
        let scale = scale.clamp(fx::ratio(1, 2), f(4));
        if scale != self.text_scale {
            self.text_scale = scale;
            self.layout_dirty = true;
        }
    }

    /// Set the insets of the display's safe area, in physical pixels.
    pub fn set_safe_area(&mut self, physical_insets: Edges) {
        if physical_insets != self.safe_physical {
            self.safe_physical = physical_insets;
            self.layout_dirty = true;
        }
    }

    fn rescale(&mut self) {
        let width = f(i32::try_from(self.physical.0).unwrap_or(i32::MAX));
        let height = f(i32::try_from(self.physical.1).unwrap_or(i32::MAX));
        // The scale, and the same value as a fraction of whole numbers
        // where one exists.
        let (base, ratio) = match self.scale_mode {
            ScaleMode::ConstantPixelSize { scale } => (scale, (Fixed::ONE, scale)),
            ScaleMode::ScaleWithScreen { reference, fit } => {
                let rw = f(i32::try_from(reference.0.max(1)).unwrap_or(i32::MAX));
                let rh = f(i32::try_from(reference.1.max(1)).unwrap_or(i32::MAX));
                let by_width = (width / rw, (rw, width));
                let by_height = (height / rh, (rh, height));
                match fit {
                    ScreenMatch::Expand => {
                        if by_width.0 <= by_height.0 {
                            by_width
                        } else {
                            by_height
                        }
                    }
                    ScreenMatch::Shrink => {
                        if by_width.0 >= by_height.0 {
                            by_width
                        } else {
                            by_height
                        }
                    }
                    ScreenMatch::WidthOrHeight(blend) => {
                        let blend = blend.clamp(Fixed::ZERO, Fixed::ONE);
                        if blend == Fixed::ZERO {
                            by_width
                        } else if blend == Fixed::ONE {
                            by_height
                        } else {
                            let scale = fx::exp2(fx::lerp(
                                fx::log2(by_width.0),
                                fx::log2(by_height.0),
                                blend,
                            ));
                            (scale, (Fixed::ONE, scale))
                        }
                    }
                }
            }
        };
        self.scale = (base * self.dpi).max(fx::ratio(1, 64));
        self.logical_ratio = (ratio.0, (ratio.1 * self.dpi).max(fx::ratio(1, 64)));
        self.layout_dirty = true;
    }

    /// A physical length in logical pixels.
    #[must_use]
    pub fn to_logical(&self, physical: Fixed) -> Fixed {
        physical * self.logical_ratio.0 / self.logical_ratio.1
    }

    /// Physical pixels per logical pixel.
    #[must_use]
    pub fn scale(&self) -> Fixed {
        self.scale
    }

    /// The screen size in logical pixels.
    #[must_use]
    pub fn logical_size(&self) -> (Fixed, Fixed) {
        (
            self.to_logical(f(i32::try_from(self.physical.0).unwrap_or(i32::MAX))),
            self.to_logical(f(i32::try_from(self.physical.1).unwrap_or(i32::MAX))),
        )
    }

    /// The screen size in physical pixels.
    #[must_use]
    pub fn physical_size(&self) -> (u32, u32) {
        self.physical
    }

    // ----- frame ------------------------------------------------------

    /// Step the interface by `dt` seconds: apply bound data, run key
    /// repeat, inertia and timers, resolve styles, advance transitions
    /// and animations, and re-solve layout when anything moved.
    pub fn update(&mut self, dt: Fixed, metrics: &dyn TextMetrics) {
        let dt = dt.max(Fixed::ZERO);
        self.time += dt;
        self.apply_bindings();
        self.validate_held();
        self.tick_input(dt);
        self.tick_widgets(dt);
        self.project_anchors();
        self.restyle();
        self.animate(dt);
        if self.layout_dirty {
            self.solve(metrics);
        }
        if self.realise_virtual(metrics) {
            self.restyle();
        }
        self.follow_dropdown(metrics);
        self.after_layout();
        self.refresh_hover();
        self.restyle();
    }

    /// Solve layout now, without stepping time.
    pub fn layout_now(&mut self, metrics: &dyn TextMetrics) {
        self.restyle();
        self.solve(metrics);
    }

    fn solve(&mut self, metrics: &dyn TextMetrics) {
        self.layout_dirty = false;
        self.solve_generation = self.solve_generation.wrapping_add(1).max(1);
        let (width, height) = self.logical_size();
        let safe = Rect::new(
            self.to_logical(self.safe_physical.left),
            self.to_logical(self.safe_physical.top),
            width - self.to_logical(self.safe_physical.left + self.safe_physical.right),
            height - self.to_logical(self.safe_physical.top + self.safe_physical.bottom),
        );
        self.mark_wrapping();
        let mut solver = Solver {
            els: &mut self.els,
            metrics,
            text_scale: self.text_scale,
            pool: &mut self.pool,
            generation: self.solve_generation,
            measures: 0,
            safe,
        };
        solver.arrange(0, Rect::new(Fixed::ZERO, Fixed::ZERO, width, height), 0);
        self.solve_measures = solver.measures;
        self.clamp_scrolls();
    }

    /// Bring every scroll view's offset back inside its content: after
    /// a solve the content may have shrunk under it.
    fn clamp_scrolls(&mut self) {
        for at in 0..self.scrollers.len() {
            let id = self.scrollers[at];
            let limit = self.scroll_limit(id);
            let Some(el) = self.el_mut(id) else {
                continue;
            };
            let clamped = (
                el.scroll.0.min(limit.0).max(Fixed::ZERO),
                el.scroll.1.min(limit.1).max(Fixed::ZERO),
            );
            if clamped != el.scroll {
                el.scroll = clamped;
                self.emit(Event::Scrolled(id));
            }
        }
    }

    /// How many element measurements the last full layout solve
    /// computed. A solve is linear in the number of elements; this is
    /// the number to watch when a deep tree is suspected of costing
    /// more.
    #[must_use]
    pub fn last_solve_measures(&self) -> u32 {
        self.solve_measures
    }

    /// Flag every element that wraps text or flex lines, and all its
    /// ancestors. Each walk up stops at the first ancestor already
    /// flagged, so the pass is linear.
    fn mark_wrapping(&mut self) {
        for el in &mut self.els {
            el.subtree_wraps = false;
        }
        for index in 0..self.els.len() {
            let el = &self.els[index];
            let wraps = el.live
                && (el.c_layout.wrap
                    || (el.text.is_some() && el.text_style.wrap)
                    || el.virtual_content.is_some());
            if !wraps {
                continue;
            }
            let mut at = index;
            while !self.els[at].subtree_wraps {
                self.els[at].subtree_wraps = true;
                let parent = self.els[at].parent;
                if parent == NIL {
                    break;
                }
                at = parent as usize;
            }
        }
    }

    /// Re-arrange one subtree inside the box it already has.
    pub(crate) fn rearrange(&mut self, index: u32, metrics: &dyn TextMetrics) {
        self.solve_generation = self.solve_generation.wrapping_add(1).max(1);
        let rect = self.els[index as usize].rect;
        let mut solver = Solver {
            els: &mut self.els,
            metrics,
            text_scale: self.text_scale,
            pool: &mut self.pool,
            generation: self.solve_generation,
            measures: 0,
            safe: rect,
        };
        solver.arrange(index, rect, 1);
    }

    /// Resolve the style of every element marked stale, and of
    /// everything under it.
    pub(crate) fn restyle(&mut self) {
        if !self.style_dirty {
            return;
        }
        self.style_dirty = false;
        let mut walk = core::mem::take(&mut self.walk);
        walk.clear();
        walk.push((0, false));
        // The overlay layers (modals, popups, toasts, tooltips) take
        // their text style from the user root, so they are restyled
        // whenever its text style changes. Children are pushed in
        // reverse and so popped in document order: the root is resolved
        // before the layers that read it.
        let root = self.user_root.index;
        let mut root_text_changed = false;
        while let Some((index, forced)) = walk.pop() {
            let el = &self.els[index as usize];
            let overlay = el.parent == 0 && index != root;
            let dirty = forced || el.style_dirty || (overlay && root_text_changed);
            if dirty {
                let before = el.text_style;
                self.cascade(index);
                if index == root && self.els[index as usize].text_style != before {
                    root_text_changed = true;
                }
            }
            for child in self.els[index as usize].children.iter().rev() {
                walk.push((child.index, dirty));
            }
        }
        self.walk = walk;
    }

    fn cascade(&mut self, index: u32) {
        const INHERITED: State = State(
            State::HOVER.0
                | State::PRESSED.0
                | State::FOCUSED.0
                | State::CHECKED.0
                | State::SELECTED.0
                | State::OPEN.0
                | State::DISABLED.0
                | State::FOCUS_RING.0,
        );
        let parent = self.els[index as usize].parent;
        let (parent_state, mut parent_text) = if parent == NIL {
            (State::NONE, TextStyle::default())
        } else {
            let el = &self.els[parent as usize];
            (el.eff_state, el.text_style)
        };
        // An overlay layer hangs off the screen beside the user root,
        // but its text is the root's text: the theme's ink and size, and
        // whatever face or colour the game gave its root.
        if parent == 0 && index != self.user_root.index {
            parent_text = self.els[self.user_root.index as usize].text_style;
        }
        let mut layout = core::mem::take(&mut self.scratch_layout);
        let el = &mut self.els[index as usize];
        let mut state = el.state;
        if !el.enabled || parent_state.contains(State::DISABLED) {
            state = state.with(State::DISABLED);
        }
        if el.part {
            state = state.with(State(parent_state.0 & INHERITED.0));
        }
        // A disabled control does not answer the pointer, so it does not
        // look as if it did.
        if state.contains(State::DISABLED) {
            state = state.without(State::HOVER.with(State::PRESSED));
        }
        layout.clone_from(&el.layout);
        let mut look = el.look;
        let defaults = TextStyle::default();
        let mut mask = 0u8;
        if look.text.color != defaults.color {
            mask |= text_bits::COLOR;
        }
        if look.text.size != defaults.size {
            mask |= text_bits::SIZE;
        }
        if look.text.font != defaults.font {
            mask |= text_bits::FONT;
        }
        if look.text.bold != defaults.bold {
            mask |= text_bits::BOLD;
        }
        for rule in &self.rules {
            let class_ok = rule.class == ANY_CLASS || el.classes.contains(&rule.class);
            if class_ok && state.contains(rule.on) && !state.intersects(rule.off) {
                for prop in &self.rule_props[rule.start as usize..rule.end as usize] {
                    prop.apply(&mut layout, &mut look, &mut mask);
                }
            }
        }
        for prop in &el.inline {
            prop.apply(&mut layout, &mut look, &mut mask);
        }
        if mask & text_bits::COLOR == 0 {
            look.text.color = parent_text.color;
        }
        if mask & text_bits::SIZE == 0 {
            look.text.size = parent_text.size;
        }
        if mask & text_bits::FONT == 0 {
            look.text.font = parent_text.font;
        }
        if mask & text_bits::BOLD == 0 {
            look.text.bold = parent_text.bold;
        }

        let text_moved = {
            let old = el.text_style;
            let new = look.text;
            old.size != new.size
                || old.font != new.font
                || old.bold != new.bold
                || old.wrap != new.wrap
                || old.ellipsis != new.ellipsis
                || old.max_lines != new.max_lines
                || old.fit != new.fit
                || old.align != new.align
                || old.valign != new.valign
                || old.line_spacing != new.line_spacing
        };
        let layout_moved = layout != el.c_layout || text_moved;
        if look != el.c_look || layout_moved {
            let animate =
                el.styled && look.transition.duration > Fixed::ZERO && !self.reduced_motion;
            if animate {
                // A size whose target did not change keeps its run — its
                // start, clock and timing — whatever else was restyled; a
                // new target starts a new run from the size shown now.
                let spec = look.transition;
                let run = |running: Option<SizeRun>,
                           old: Length,
                           new: Length,
                           shown: Option<Fixed>|
                 -> Option<SizeRun> {
                    match (old, new) {
                        (Length::Px(a), Length::Px(b)) if a == b => running.or_else(|| {
                            shown.map(|from| SizeRun {
                                from,
                                elapsed: Fixed::ZERO,
                                spec,
                            })
                        }),
                        (Length::Px(a), Length::Px(_)) => Some(SizeRun {
                            from: shown.unwrap_or(a),
                            elapsed: Fixed::ZERO,
                            spec,
                        }),
                        _ => None,
                    }
                };
                let running = el.transition.map_or((None, None), |running| running.size);
                el.transition = Some(Transitioning {
                    from: el.shown,
                    elapsed: Fixed::ZERO,
                    size: (
                        run(running.0, el.c_layout.width, layout.width, el.anim_size.0),
                        run(running.1, el.c_layout.height, layout.height, el.anim_size.1),
                    ),
                });
                if !self.active.contains(&index) {
                    self.active.push(index);
                }
            } else {
                el.transition = None;
                if el.playing.is_none() {
                    el.shown = look;
                    el.anim_size = (None, None);
                }
            }
        }
        el.c_look = look;
        el.text_style = look.text;
        el.eff_state = state;
        el.style_dirty = false;
        el.styled = true;
        core::mem::swap(&mut el.c_layout, &mut layout);
        self.scratch_layout = layout;
        if layout_moved {
            self.layout_dirty = true;
        }
    }

    /// Advance every running transition and animation by `dt`.
    fn animate(&mut self, dt: Fixed) {
        if self.active.is_empty() {
            return;
        }
        let mut active = core::mem::take(&mut self.active);
        let mut scratch_a = core::mem::take(&mut self.scratch_layout);
        let mut scratch_b = core::mem::take(&mut self.scratch_layout_b);
        let reduced = self.reduced_motion;
        active.retain(|&index| {
            let el = &mut self.els[index as usize];
            if !el.live {
                return false;
            }
            let mut running = false;
            let mut moved_layout = false;
            let mut base = el.c_look;
            let mut size = (None, None);

            if let Some(mut transition) = el.transition {
                let progress = |elapsed: Fixed, spec: Transition| {
                    if reduced || spec.duration <= Fixed::ZERO {
                        Fixed::ONE
                    } else {
                        ((elapsed - spec.delay) / spec.duration).clamp(Fixed::ZERO, Fixed::ONE)
                    }
                };
                transition.elapsed += dt;
                let spec = el.c_look.transition;
                let t = progress(transition.elapsed, spec);
                let look_running = t < Fixed::ONE;
                if look_running {
                    base = transition.from.lerp(&el.c_look, spec.easing.apply(t));
                }
                let had_size = transition.size != (None, None);
                let step = |run: &mut Option<SizeRun>, to: Length| -> Option<Fixed> {
                    let going = run.as_mut()?;
                    going.elapsed += dt;
                    let t = progress(going.elapsed, going.spec);
                    match to {
                        Length::Px(to) if t < Fixed::ONE => {
                            Some(fx::lerp(going.from, to, going.spec.easing.apply(t)))
                        }
                        _ => {
                            *run = None;
                            None
                        }
                    }
                };
                size = (
                    step(&mut transition.size.0, el.c_layout.width),
                    step(&mut transition.size.1, el.c_layout.height),
                );
                // A size that just arrived moves layout one last time.
                moved_layout |= had_size;
                if look_running || size != (None, None) {
                    el.transition = Some(transition);
                    running = true;
                } else {
                    el.transition = None;
                }
            }

            if let Some(mut playing) = el.playing {
                playing.elapsed += dt;
                let Some(animation) = self.animations.get(playing.animation.0 as usize) else {
                    el.playing = None;
                    return running;
                };
                let duration = animation.duration.max(Fixed::EPSILON);
                let local = (playing.elapsed - animation.delay) / duration;
                let pass = fx::floor(local.max(Fixed::ZERO)).trunc_int();
                let ended = animation.iterations != 0 && pass >= i64::from(animation.iterations);
                let finished = ended || reduced;
                if finished && !animation.hold {
                    el.playing = None;
                    moved_layout = true;
                } else if local >= Fixed::ZERO || finished {
                    let mut frac = if finished {
                        Fixed::ONE
                    } else {
                        local - fx::floor(local)
                    };
                    let backwards = animation.alternate
                        && (if finished {
                            i64::from(animation.iterations) - 1
                        } else {
                            pass
                        }) % 2
                            == 1;
                    if backwards {
                        frac = Fixed::ONE - frac;
                    }
                    scratch_a.clone_from(&el.c_layout);
                    let mut look_a = base;
                    let mut mask = 0u8;
                    let mut previous_at = Fixed::ZERO;
                    let mut next = None;
                    for frame in &animation.keyframes {
                        if frame.at <= frac {
                            for prop in &frame.props {
                                prop.apply(&mut scratch_a, &mut look_a, &mut mask);
                            }
                            previous_at = frame.at;
                        } else {
                            next = Some(frame);
                            break;
                        }
                    }
                    let mut shown = look_a;
                    let mut width = scratch_a.width;
                    let mut height = scratch_a.height;
                    if let Some(frame) = next {
                        scratch_b.clone_from(&scratch_a);
                        let mut look_b = look_a;
                        for prop in &frame.props {
                            prop.apply(&mut scratch_b, &mut look_b, &mut mask);
                        }
                        let span = (frame.at - previous_at).max(Fixed::EPSILON);
                        let eased = animation.easing.apply((frac - previous_at) / span);
                        shown = look_a.lerp(&look_b, eased);
                        let blend = |a: Length, b: Length| match (a, b) {
                            (Length::Px(a), Length::Px(b)) => Length::Px(fx::lerp(a, b, eased)),
                            _ => a,
                        };
                        width = blend(scratch_a.width, scratch_b.width);
                        height = blend(scratch_a.height, scratch_b.height);
                    }
                    base = shown;
                    let override_px = |animated: Length, resolved: Length| match animated {
                        Length::Px(value) if animated != resolved => Some(value),
                        _ => None,
                    };
                    let animated = (
                        override_px(width, el.c_layout.width),
                        override_px(height, el.c_layout.height),
                    );
                    if animated != (None, None) {
                        size = animated;
                    }
                    moved_layout |= animated != (None, None) || el.anim_size != size;
                    el.playing = Some(playing);
                    running |= !finished;
                } else {
                    el.playing = Some(playing);
                    running = true;
                }
            }

            el.shown = base;
            if el.anim_size != size {
                el.anim_size = size;
                moved_layout = true;
            }
            if moved_layout {
                self.layout_dirty = true;
            }
            running
        });
        self.active = active;
        self.scratch_layout = scratch_a;
        self.scratch_layout_b = scratch_b;
    }

    // ----- solved geometry --------------------------------------------

    /// The displacement of `index` from its laid-out place: the scroll
    /// of every scrolling ancestor and the shift of itself and its
    /// ancestors.
    pub(crate) fn displacement(&self, index: u32) -> (Fixed, Fixed) {
        let mut at = index;
        let mut offset = self.els[at as usize].shift;
        loop {
            let parent = self.els[at as usize].parent;
            if parent == NIL {
                return offset;
            }
            let el = &self.els[parent as usize];
            offset = (
                offset.0 + el.shift.0 - el.scroll.0,
                offset.1 + el.shift.1 - el.scroll.1,
            );
            at = parent;
        }
    }

    /// The element's box on screen, in logical pixels, as of the last
    /// update: scrolling and world anchoring applied, draw-time
    /// transforms not.
    #[must_use]
    pub fn rect(&self, id: ElementId) -> Option<Rect> {
        let index = self.idx(id)?;
        let (dx, dy) = self.displacement(index);
        Some(self.els[index as usize].rect.translated(dx, dy))
    }

    /// The element's box on screen in physical pixels.
    #[must_use]
    pub fn physical_rect(&self, id: ElementId) -> Option<Rect> {
        self.rect(id).map(|rect| rect.scaled(self.scale))
    }

    /// The size of the element's content: larger than its box when it
    /// overflows.
    #[must_use]
    pub fn content_size(&self, id: ElementId) -> Option<(Fixed, Fixed)> {
        self.el(id).map(|el| el.content)
    }

    /// The events queued since the last drain, oldest first.
    pub fn drain_events(&mut self) -> std::vec::Drain<'_, Event> {
        self.events.drain(..)
    }

    pub(crate) fn emit(&mut self, event: Event) {
        // The queue is bounded: a game that never drains must not grow
        // the heap forever. The oldest events go first.
        if self.events.len() >= 4096 {
            self.events.drain(..1024);
        }
        self.events.push(event);
    }

    pub(crate) fn set_state_at(&mut self, index: u32, state: State, on: bool) {
        let el = &mut self.els[index as usize];
        let next = el.state.set(state, on);
        if next != el.state {
            el.state = next;
            el.style_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Fold the interface's state into one number, FNV-1a, elements in
    /// index order.
    ///
    /// **What is folded:** the pointer, the hover, press and focus ids,
    /// the running fold of every decision made (focus moves, clicks,
    /// value changes, drops, submits), the modal depth; and for every
    /// live element its identity, parent, visibility, enabled flag,
    /// state bits, solved rectangle, scroll offset, the bytes of its
    /// text, and its widget's value (checked, slider and progress
    /// values, selection, caret). Two runs fed the same inputs with the
    /// same metrics answer the same digest.
    ///
    /// Also folded, because each changes what the next input does: the
    /// pointer capture and drag in progress, the open dropdown or menu
    /// and where its face was, whether the focus ring shows, the last
    /// device, where focus last was and what a menu gives focus back
    /// to, a focus waiting to be scrolled into view, a held Submit, the
    /// key or direction being repeated, the modal stack with the focus
    /// each modal returns, whether the pointer has been seen; per
    /// element its focusability, its scroll velocity, its world-anchor
    /// shift and culling, whether its grid left it out, the frames it
    /// is held back from drawing and, for a list row, the item it
    /// shows; per virtual list its pending focus, pending refresh and
    /// realised range.
    ///
    /// **What is left out:** authored styles and the looks they resolve
    /// to (they reach the digest through the rectangles and states they
    /// cause), animation and transition progress, timers (tooltip
    /// delay, key repeat delay, toast lifetimes; hold progress is
    /// folded), other authored wiring (navigation links and order,
    /// focus scopes, drag payloads, bindings), the queued events and the
    /// bound data store. With metrics from a
    /// real font the rectangles depend on that font's arithmetic, which
    /// is single IEEE multiplications and divisions rounded once to
    /// fixed-point: expected, not yet verified, to agree across
    /// machines.
    #[must_use]
    pub fn digest(&self) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut fold = |value: u64| {
            for byte in value.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(PRIME);
            }
        };
        let id = |id: Option<ElementId>| {
            id.map_or(u64::MAX, |id| {
                (u64::from(id.index) << 32) | u64::from(id.generation)
            })
        };
        let fixed = |value: Fixed| value.to_bits().cast_unsigned();
        fold(fixed(self.pointer.0));
        fold(fixed(self.pointer.1));
        fold(id(self.hover_chain.first().copied()));
        fold(id(self.pressed));
        fold(id(self.focus));
        fold(self.decisions);
        fold(self.modals.len() as u64);
        match self.capture {
            Capture::None => fold(0),
            Capture::Slider(slider) => {
                fold(1);
                fold(id(Some(slider)));
            }
            Capture::ScrollDrag {
                id: view,
                press,
                start,
                moved,
            } => {
                fold(2 | (u64::from(moved) << 8));
                fold(id(Some(view)));
                for value in [press.0, press.1, start.0, start.1] {
                    fold(fixed(value));
                }
            }
            Capture::ScrollThumb {
                id: view,
                vertical,
                grab,
            } => {
                fold(3 | (u64::from(vertical) << 8));
                fold(id(Some(view)));
                fold(fixed(grab));
            }
            Capture::TextSelect(field) => {
                fold(4);
                fold(id(Some(field)));
            }
            Capture::WindowMove {
                id: window,
                press,
                start_offset,
                start_rect,
            } => {
                fold(5);
                fold(id(Some(window)));
                for value in [
                    press.0,
                    press.1,
                    start_offset.left,
                    start_offset.top,
                    start_offset.right,
                    start_offset.bottom,
                    start_rect.x,
                    start_rect.y,
                    start_rect.width,
                    start_rect.height,
                ] {
                    fold(fixed(value));
                }
            }
        }
        if let Some(drag) = self.drag {
            fold(id(Some(drag.source)));
            fold(drag.payload);
            fold(u64::from(drag.active));
            fold(id(drag.over));
            fold(fixed(drag.origin.0));
            fold(fixed(drag.origin.1));
        }
        fold(id(self.open_dropdown.map(|open| open.0)));
        fold(id(self.open_dropdown.map(|open| open.1)));
        fold(u64::from(self.focus_visible) | ((self.last_device as u64) << 8));
        let rect = |rect: Option<Rect>| {
            rect.map_or([Fixed::MIN; 4], |rect| {
                [rect.x, rect.y, rect.width, rect.height]
            })
        };
        for value in rect(self.last_focus_rect) {
            fold(fixed(value));
        }
        fold(id(self.menu_return));
        if self.open_dropdown.is_some() {
            for value in rect(Some(self.dropdown_anchor)) {
                fold(fixed(value));
            }
        }
        fold(
            u64::from(self.reveal_pending)
                | (u64::from(self.submit_held) << 1)
                | (u64::from(self.pointer_seen) << 2),
        );
        match self.repeat.map(|repeat| repeat.what) {
            None => fold(0),
            Some(Repeated::Nav(action)) => fold(1 | ((action as u64) << 8)),
            Some(Repeated::Key(key, mods)) => fold(
                2 | ((key as u64) << 8)
                    | (u64::from(mods.shift) << 16)
                    | (u64::from(mods.ctrl) << 17)
                    | (u64::from(mods.alt) << 18),
            ),
        }
        for modal in &self.modals {
            fold(id(Some(modal.backdrop)));
            fold(id(Some(modal.panel)));
            fold(id(modal.previous_focus));
        }
        for (index, el) in self.els.iter().enumerate() {
            if !el.live {
                continue;
            }
            fold(index as u64);
            fold(u64::from(el.generation));
            fold(u64::from(el.parent));
            fold(
                u64::from(el.visible)
                    | (u64::from(el.enabled) << 1)
                    | (u64::from(el.focusable) << 2)
                    | (u64::from(el.settle) << 3)
                    | (u64::from(el.state.0) << 16),
            );
            fold(el.virtual_index.map_or(u64::MAX, u64::from));
            for value in [
                el.rect.x,
                el.rect.y,
                el.rect.width,
                el.rect.height,
                el.scroll.0,
                el.scroll.1,
                el.shift.0,
                el.shift.1,
            ] {
                fold(fixed(value));
            }
            fold(u64::from(el.culled) | (u64::from(el.overflowed) << 1));
            if let Some(content) = &el.text {
                fold(content.plain.len() as u64);
                for chunk in content.plain.as_bytes().chunks(8) {
                    let mut word = [0u8; 8];
                    word[..chunk.len()].copy_from_slice(chunk);
                    fold(u64::from_le_bytes(word));
                }
            }
            match &el.widget {
                Widget::Toggle { checked } | Widget::Radio { checked, .. } => {
                    fold(u64::from(*checked));
                }
                Widget::Slider { value, .. } | Widget::Progress { value, .. } => {
                    fold(fixed(*value));
                }
                Widget::Hold { held, .. } => fold(fixed(*held)),
                Widget::Pips { filled } => fold(u64::from(*filled)),
                Widget::Tabs { selected, .. } => fold(u64::from(*selected)),
                Widget::Dropdown(state) | Widget::Selector(state) => {
                    fold(u64::from(state.selected));
                }
                Widget::Scroll(state) => {
                    fold(state.selected.map_or(u64::MAX, u64::from));
                    fold(fixed(state.velocity.0));
                    fold(fixed(state.velocity.1));
                    fold(u64::from(state.dragging) | (u64::from(state.refresh) << 1));
                    fold(state.pending_focus.map_or(u64::MAX, u64::from));
                    match state.realised {
                        None => fold(u64::MAX),
                        Some((first, last, count)) => {
                            fold((u64::from(first) << 32) | u64::from(last));
                            fold(u64::from(count));
                        }
                    }
                }
                Widget::TextInput(state) => {
                    fold(u64::from(state.caret));
                    fold(u64::from(state.anchor));
                }
                Widget::TreeItem { expanded, .. } => fold(u64::from(*expanded)),
                Widget::Tree { selected } => fold(id(*selected)),
                _ => {}
            }
        }
        hash
    }

    pub(crate) fn record(&mut self, kind: u64, id: ElementId, value: u64) {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash = self.decisions ^ 0xcbf2_9ce4_8422_2325;
        for word in [
            kind,
            (u64::from(id.index) << 32) | u64::from(id.generation),
            value,
        ] {
            for byte in word.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(PRIME);
            }
        }
        self.decisions = hash;
    }
}
