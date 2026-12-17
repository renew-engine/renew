//! Data binding and the localisation hook.
//!
//! The interface keeps a small keyed store. The game writes values into
//! it; elements bound to a key are updated on the next
//! [`Interface::update`], and only when the value actually changed. In
//! the other direction, a bound widget the player changed writes its
//! new value back and the key is reported by
//! [`Interface::take_changed_data`].

use renew_fixed::Fixed;

use super::fx::{self, f};
use super::tree::{ElementId, Interface};
use super::types::ImageFill;

/// A value a widget holds or a key is bound to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Value {
    /// Nothing.
    #[default]
    None,
    /// On or off.
    Bool(bool),
    /// A number.
    Number(Fixed),
    /// A whole number: an index or a count.
    Int(i64),
    /// Text.
    Text(String),
    /// An element: a tree's selected row.
    Element(ElementId),
}

impl Value {
    /// The value as a number, when it has one. An `Int` outside the
    /// `i32` range saturates toward its sign.
    #[must_use]
    pub fn number(&self) -> Option<Fixed> {
        match self {
            Self::Number(value) => Some(*value),
            // Saturates toward its sign at the edge of the `i32` range.
            Self::Int(value) => Some(f(i32::try_from(
                (*value).clamp(i64::from(i32::MIN), i64::from(i32::MAX)),
            )
            .unwrap_or(0))),
            Self::Bool(value) => Some(if *value { Fixed::ONE } else { Fixed::ZERO }),
            _ => None,
        }
    }

    /// The value as a truth, when it has one.
    #[must_use]
    pub fn truth(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::Number(value) => Some(*value != Fixed::ZERO),
            Self::Int(value) => Some(*value != 0),
            _ => None,
        }
    }

    /// The value as display text. Numbers show up to two decimals.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        self.write_text(&mut text);
        text
    }

    /// Write the value's display text into `out`, replacing what it
    /// held and keeping its allocation.
    pub fn write_text(&self, out: &mut String) {
        use core::fmt::Write;
        out.clear();
        // Writing to a `String` cannot fail.
        let _ = match self {
            Self::None => Ok(()),
            Self::Bool(true) => out.write_str("On"),
            Self::Bool(false) => out.write_str("Off"),
            Self::Int(value) => write!(out, "{value}"),
            Self::Text(text) => out.write_str(text),
            Self::Element(id) => write!(out, "#{}", id.index()),
            Self::Number(value) => {
                let hundredths = fx::round(*value * f(100)).trunc_int();
                let sign = if hundredths < 0 { "-" } else { "" };
                let whole = hundredths.unsigned_abs() / 100;
                let fraction = hundredths.unsigned_abs() % 100;
                if fraction == 0 {
                    write!(out, "{sign}{whole}")
                } else if fraction.is_multiple_of(10) {
                    write!(out, "{sign}{whole}.{}", fraction / 10)
                } else {
                    write!(out, "{sign}{whole}.{fraction:02}")
                }
            }
        };
    }
}

/// Which part of an element a bound key drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindTarget {
    /// The element's text.
    Text,
    /// A slider, progress bar or pip meter's value. Two-way for
    /// sliders.
    Value,
    /// A toggle or radio's checked state. Two-way.
    Checked,
    /// A tab set, dropdown or list's selected index. Two-way.
    Selected,
    /// Whether the element is visible.
    Visible,
    /// Whether the element is enabled.
    Enabled,
    /// The fill amount of the element's image.
    FillAmount,
    /// A text field's contents. Two-way.
    Input,
}

/// One element-to-key binding.
#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub element: ElementId,
    pub key: String,
    pub target: BindTarget,
}

impl Interface {
    /// Bind part of an element to a data key. The current value, if
    /// any, is applied on the next update.
    pub fn bind(&mut self, id: ElementId, key: &str, target: BindTarget) {
        if !self.is_live(id) {
            return;
        }
        self.bindings.push(Binding {
            element: id,
            key: key.to_owned(),
            target,
        });
        if let Some(entry) = self.data.get_mut(key) {
            entry.1 = true;
        }
    }

    /// Remove every binding of the element.
    pub fn unbind(&mut self, id: ElementId) {
        self.bindings.retain(|binding| binding.element != id);
    }

    /// Write a value. Elements bound to `key` update on the next
    /// [`Self::update`] if the value differs from what was there.
    pub fn set_data(&mut self, key: &str, value: Value) {
        match self.data.get_mut(key) {
            Some(entry) => {
                if entry.0 != value {
                    *entry = (value, true);
                }
            }
            None => {
                self.data.insert(key.to_owned(), (value, true));
            }
        }
    }

    /// Read a value.
    #[must_use]
    pub fn data(&self, key: &str) -> Option<&Value> {
        self.data.get(key).map(|entry| &entry.0)
    }

    /// The keys bound widgets wrote since the last call, oldest first.
    pub fn take_changed_data(&mut self) -> Vec<String> {
        core::mem::take(&mut self.changed_keys)
    }

    /// Push every changed value into the elements bound to it.
    pub(crate) fn apply_bindings(&mut self) {
        if self.bindings.is_empty() || !self.data.values().any(|entry| entry.1) {
            return;
        }
        // The store and the binding list step aside while values are
        // applied, so each is read by reference and nothing is cloned;
        // applying a value never touches either.
        let bindings = core::mem::take(&mut self.bindings);
        let mut data = core::mem::take(&mut self.data);
        for binding in &bindings {
            if let Some((value, true)) = data.get(&binding.key) {
                self.apply_binding(binding.element, binding.target, value);
            }
        }
        for entry in data.values_mut() {
            entry.1 = false;
        }
        self.data = data;
        self.bindings = bindings;
    }

    /// Show one value in one bound element. Bound text is shown
    /// verbatim: it is data, so brackets in it are not markup.
    fn apply_binding(&mut self, id: ElementId, target: BindTarget, value: &Value) {
        match target {
            BindTarget::Text => {
                if let Value::Text(text) = value {
                    self.set_plain_text(id, text);
                } else {
                    let mut text = core::mem::take(&mut self.scratch_format);
                    value.write_text(&mut text);
                    self.set_plain_text(id, &text);
                    self.scratch_format = text;
                }
            }
            BindTarget::Value => {
                if let Some(number) = value.number() {
                    self.set_value(id, number);
                }
            }
            BindTarget::Checked => {
                if let Some(truth) = value.truth() {
                    self.set_checked(id, truth);
                }
            }
            BindTarget::Selected => {
                if let Some(number) = value.number() {
                    self.set_selected(id, u32::try_from(number.trunc_int()).unwrap_or(0));
                }
            }
            BindTarget::Visible => {
                if let Some(truth) = value.truth() {
                    self.set_visible(id, truth);
                }
            }
            BindTarget::Enabled => {
                if let Some(truth) = value.truth() {
                    self.set_enabled(id, truth);
                }
            }
            BindTarget::FillAmount => {
                if let (Some(number), Some(image)) = (value.number(), self.image_mut(id)) {
                    let amount = number.max(Fixed::ZERO).min(Fixed::ONE);
                    image.fill = match image.fill {
                        ImageFill::Full => ImageFill::Horizontal {
                            amount,
                            from_right: false,
                        },
                        ImageFill::Horizontal { from_right, .. } => {
                            ImageFill::Horizontal { amount, from_right }
                        }
                        ImageFill::Vertical { from_top, .. } => {
                            ImageFill::Vertical { amount, from_top }
                        }
                        ImageFill::Radial {
                            start, clockwise, ..
                        } => ImageFill::Radial {
                            amount,
                            start,
                            clockwise,
                        },
                    };
                }
            }
            BindTarget::Input => {
                if let Value::Text(text) = value {
                    self.set_input_text(id, text);
                }
            }
        }
    }

    /// A widget's value changed by the player's hand: write the value
    /// back to whatever key the widget is bound to, show it at once in
    /// every other element bound to that key, and emit the event.
    pub(crate) fn changed(&mut self, id: ElementId, value: Value) {
        let fold = match &value {
            Value::Bool(truth) => u64::from(*truth),
            Value::Number(number) => number.to_bits().cast_unsigned(),
            Value::Int(int) => int.cast_unsigned(),
            Value::Text(text) => text.len() as u64,
            Value::Element(element) => u64::from(element.index()),
            Value::None => 0,
        };
        self.record(3, id, fold);
        let bindings = core::mem::take(&mut self.bindings);
        for binding in &bindings {
            let two_way = matches!(
                binding.target,
                BindTarget::Value | BindTarget::Checked | BindTarget::Selected | BindTarget::Input
            );
            if binding.element != id || !two_way {
                continue;
            }
            // Stored clean: everything bound to the key is brought up
            // to date here and now, the widget itself already shows it.
            match self.data.get_mut(&binding.key) {
                Some(entry) => {
                    entry.0.clone_from(&value);
                    entry.1 = false;
                }
                None => {
                    self.data
                        .insert(binding.key.clone(), (value.clone(), false));
                }
            }
            if !self.changed_keys.contains(&binding.key) {
                self.changed_keys.push(binding.key.clone());
            }
            for other in &bindings {
                if other.key == binding.key && other.element != id {
                    self.apply_binding(other.element, other.target, &value);
                }
            }
        }
        self.bindings = bindings;
        self.emit(super::Event::Changed { id, value });
    }

    /// Whether text keys were set since the last [`Self::localize`].
    #[must_use]
    pub fn needs_localize(&self) -> bool {
        self.localize_pending
    }

    /// Resolve every element whose text came from a key
    /// ([`Self::set_text_key`]) through `resolve`. Call when keys were
    /// added and whenever the language changes. A key `resolve` does
    /// not know keeps showing itself, so a missing string is visible.
    pub fn localize(&mut self, resolve: &dyn Fn(&str) -> Option<String>) {
        self.localize_pending = false;
        for index in 0..self.els.len() {
            let el = &mut self.els[index];
            if !el.live {
                continue;
            }
            let Some(content) = &mut el.text else {
                continue;
            };
            let Some(key) = content.key.clone() else {
                continue;
            };
            let text = resolve(&key).unwrap_or_else(|| key.clone());
            let before = core::mem::take(&mut content.plain);
            let spans_before = core::mem::take(&mut content.spans);
            super::text::parse_markup(&text, &mut content.plain, &mut content.spans);
            // Markup alone can change the size of the text.
            if before != content.plain || spans_before != content.spans {
                self.layout_dirty = true;
            }
        }
    }
}

impl Interface {
    /// Rebuild a compact [`crate::Ui`] tree — one instantiated from a
    /// compiled document, say — as kit elements under `parent`.
    ///
    /// The tree's root fills `parent`, as it filled its viewport. Each
    /// node becomes a plain element carrying the node's base
    /// layout (direction, pixel or content sizes, margin, padding, gap,
    /// grow, placement) and background. Answers the pairs of node and
    /// element, in document order, so a game can attach widgets, text
    /// and classes to what the document laid out. State tables and
    /// field contents are not carried over.
    pub fn adopt(
        &mut self,
        parent: ElementId,
        tree: &crate::Ui,
    ) -> Vec<(crate::NodeId, ElementId)> {
        use super::layout::{AlignItems, Axis, Justify, Layout};
        use super::types::{Color, Fill, Length};
        let mut pairs = Vec::new();
        let mut pending = vec![(tree.root(), parent)];
        while let Some((node, under)) = pending.pop() {
            let element = self.add(under);
            pairs.push((node, element));
            if let Some(style) = tree.base_style(node) {
                let length = |size: crate::Size| match size {
                    crate::Size::Auto => Length::Auto,
                    crate::Size::Px(value) => Length::Px(value),
                };
                let place = |align: crate::Align| match align {
                    crate::Align::Start => (Justify::Start, AlignItems::Start),
                    crate::Align::Center => (Justify::Center, AlignItems::Center),
                    crate::Align::End => (Justify::End, AlignItems::End),
                };
                self.set_layout(
                    element,
                    Layout {
                        axis: match style.direction {
                            crate::Direction::Row => Axis::Row,
                            crate::Direction::Column => Axis::Column,
                        },
                        width: length(style.width),
                        height: length(style.height),
                        margin: style.margin,
                        padding: style.padding,
                        gap: style.gap,
                        grow: f(i32::try_from(style.grow).unwrap_or(i32::MAX)),
                        justify: place(style.justify).0,
                        align: place(style.align_cross).1,
                        // The compact tree's root fills its viewport
                        // whatever its style says; here, its parent.
                        ..if node == tree.root() {
                            Layout::absolute(super::layout::Anchors::STRETCH)
                        } else {
                            Layout::default()
                        }
                    },
                );
                // The compact tree stores premultiplied bytes; the kit
                // authors straight alpha.
                let [r, g, b, a] = style.background;
                if a != 0 {
                    let straight = |channel: u8| {
                        u8::try_from((u32::from(channel) * 255 + u32::from(a) / 2) / u32::from(a))
                            .unwrap_or(u8::MAX)
                    };
                    if let Some(look) = self.look_mut(element) {
                        look.background =
                            Fill::Solid(Color::rgba(straight(r), straight(g), straight(b), a));
                    }
                }
            }
            // Reversed, so the stack pops children in document order.
            let children: Vec<_> = tree.children(node).collect();
            for child in children.into_iter().rev() {
                pending.push((child, element));
            }
        }
        pairs
    }
}
