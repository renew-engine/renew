//! Output: the interface as an ordered list of drawing commands.
//!
//! The list is renderer-agnostic data in physical pixels, still in
//! `Fixed`: plates (fill, border, corner radii, shadow), images, text
//! runs, clips and transforms, in paint order. A renderer walks it once
//! and never needs to know what a widget is.

use core::ops::Range;

use renew_fixed::Fixed;

use super::fx;
use super::layout::Overflow;
use super::text::{ELLIPSIS, FontId, Shaper, TextMetrics, span_at};
use super::tree::{ElementId, Interface};
use super::types::{Border, Color, Corners, Fill, Image, Shadow};
use super::widgets::{Widget, WidgetKind};
use crate::Rect;

/// One drawing command. Coordinates are physical pixels, origin
/// top-left, y down. Colours are sRGB with straight alpha, already
/// multiplied by every ancestor's opacity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrawCmd {
    /// A rounded rectangle: its shadow first, then its fill, then its
    /// border inside the edge.
    Plate {
        /// The box.
        rect: Rect,
        /// Corner radii, clamped by the renderer to half the box.
        radius: Corners,
        /// The fill.
        fill: Fill,
        /// The outline.
        border: Border,
        /// The shadow behind.
        shadow: Shadow,
    },
    /// An image fitted to a box, cut to rounded corners.
    Image {
        /// The box.
        rect: Rect,
        /// Corner radii of the box.
        radius: Corners,
        /// What to draw; its slice borders are scaled by `scale`.
        image: Image,
        /// Physical pixels per logical pixel, for nine-slice borders.
        scale: Fixed,
    },
    /// One run of text in a single style.
    Text {
        /// Left edge of the run.
        x: Fixed,
        /// Top of the run's line box: the baseline is the face's ascent
        /// below it.
        y: Fixed,
        /// The run, as a byte range of [`DrawList::text`].
        text: Range<u32>,
        /// The face.
        font: FontId,
        /// Pixels per em, physical.
        size: Fixed,
        /// Ink colour.
        color: Color,
        /// Whether the bold face is asked for.
        bold: bool,
        /// A halo colour behind the ink; transparent for none.
        halo: Color,
    },
    /// Something of the game's own, drawn inside an element's box.
    Custom {
        /// The tag the game gave the element.
        tag: u32,
        /// The element's box.
        rect: Rect,
        /// The element.
        element: ElementId,
    },
    /// Intersect the clip with a rounded rectangle until the matching
    /// [`DrawCmd::PopClip`].
    PushClip {
        /// The clip box.
        rect: Rect,
        /// Its corner radii.
        radius: Corners,
    },
    /// Restore the clip.
    PopClip,
    /// Multiply the transform by an affine matrix `[a, b, c, d, tx,
    /// ty]` — `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty` — until the
    /// matching [`DrawCmd::PopTransform`].
    PushTransform {
        /// The matrix.
        matrix: [Fixed; 6],
    },
    /// Restore the transform.
    PopTransform,
}

/// One frame of drawing commands and the text they refer to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrawList {
    /// The commands, in paint order.
    pub commands: Vec<DrawCmd>,
    /// Every text run, concatenated.
    pub text: String,
    /// Physical pixels per logical pixel when the list was made.
    pub scale: Fixed,
    /// The surface size in physical pixels.
    pub size: (u32, u32),
}

impl DrawList {
    /// Forget the commands, keeping the allocations.
    pub fn clear(&mut self) {
        self.commands.clear();
        self.text.clear();
    }

    /// The text of a run.
    #[must_use]
    pub fn text_of(&self, range: &Range<u32>) -> &str {
        self.text
            .get(range.start as usize..range.end as usize)
            .unwrap_or("")
    }

    fn push_text(&mut self, text: &str) -> Range<u32> {
        let start = u32::try_from(self.text.len()).unwrap_or(u32::MAX);
        self.text.push_str(text);
        start..u32::try_from(self.text.len()).unwrap_or(u32::MAX)
    }
}

/// A logical rectangle in physical pixels, edges snapped to whole
/// pixels so plates stay crisp and neighbours stay flush.
fn snap(rect: Rect, scale: Fixed) -> Rect {
    let x = fx::round(rect.x * scale);
    let y = fx::round(rect.y * scale);
    Rect::new(
        x,
        y,
        fx::round(rect.right() * scale) - x,
        fx::round(rect.bottom() * scale) - y,
    )
}

impl Interface {
    /// Write this frame's drawing commands to `out`, replacing what it
    /// held. `metrics` must be the metrics the last update laid out
    /// with.
    pub fn draw(&self, metrics: &dyn TextMetrics, out: &mut DrawList) {
        out.clear();
        out.scale = self.scale;
        out.size = self.physical;
        let (width, height) = self.logical_size();
        let screen = Rect::new(Fixed::ZERO, Fixed::ZERO, width, height);
        self.paint(
            0,
            (Fixed::ZERO, Fixed::ZERO),
            Fixed::ONE,
            Some(screen),
            metrics,
            out,
            0,
        );
    }

    fn paint(
        &self,
        index: u32,
        offset: (Fixed, Fixed),
        opacity: Fixed,
        cull: Option<Rect>,
        metrics: &dyn TextMetrics,
        out: &mut DrawList,
        depth: u32,
    ) {
        let el = &self.els[index as usize];
        if !el.shown_at_all() || el.settle > 0 || depth > super::layout::MAX_DEPTH {
            return;
        }
        let look = &el.shown;
        let opacity = opacity * look.opacity.clamp(Fixed::ZERO, Fixed::ONE);
        if opacity <= Fixed::ZERO {
            return;
        }
        let scale = self.scale;
        let offset = (offset.0 + el.shift.0, offset.1 + el.shift.1);
        let logical = el.rect.translated(offset.0, offset.1);
        let rect = snap(logical, scale);
        let radius = look.radius.scaled(scale);

        let transformed = !look.transform.is_identity();
        // Culling: `cull` is the visible region in logical pixels, known
        // only while no transform is in force. An element wholly outside
        // it draws nothing of its own, and nothing at all if it clips
        // its children.
        let cull = if transformed { None } else { cull };
        let clips = el.c_layout.overflow == Overflow::Clip;
        let mut own_visible = true;
        if let Some(region) = cull {
            let reach = look.shadow.blur
                + look.shadow.spread.abs()
                + look.shadow.dx.abs()
                + look.shadow.dy.abs();
            let grown = Rect::new(
                logical.x - reach,
                logical.y - reach,
                logical.width + reach + reach,
                logical.height + reach + reach,
            );
            let seen = grown.intersection(&region);
            own_visible = seen.width > Fixed::ZERO && seen.height > Fixed::ZERO;
            if !own_visible && clips {
                return;
            }
        }
        let cull = if clips {
            cull.map(|region| region.intersection(&logical))
        } else {
            cull
        };
        if transformed {
            let mut transform = look.transform;
            transform.translate = (transform.translate.0 * scale, transform.translate.1 * scale);
            out.commands.push(DrawCmd::PushTransform {
                matrix: transform.matrix(rect),
            });
        }

        let border = Border {
            width: look.border.width * scale,
            color: look.border.color.faded(opacity),
        };
        let shadow = Shadow {
            dx: look.shadow.dx * scale,
            dy: look.shadow.dy * scale,
            blur: look.shadow.blur * scale,
            spread: look.shadow.spread * scale,
            color: look.shadow.color.faded(opacity),
        };
        let fill = match look.background {
            Fill::None => Fill::None,
            Fill::Solid(color) => Fill::Solid(color.faded(opacity)),
            Fill::Linear { from, to, angle } => Fill::Linear {
                from: from.faded(opacity),
                to: to.faded(opacity),
                angle,
            },
        };
        let has_border = border.width > Fixed::ZERO && border.color.a != 0;
        if own_visible && (fill.is_visible() || has_border || shadow.color.a != 0) {
            out.commands.push(DrawCmd::Plate {
                rect,
                radius,
                fill,
                border,
                shadow,
            });
        }
        if let Some(image) = el.image.filter(|_| own_visible) {
            out.commands.push(DrawCmd::Image {
                rect,
                radius,
                image: Image {
                    tint: image.tint.faded(opacity),
                    ..image
                },
                scale,
            });
        }
        if clips {
            out.commands.push(DrawCmd::PushClip { rect, radius });
        }
        // Inside the element's own clip, under its text and children.
        if let Some(tag) = el.custom_draw.filter(|_| own_visible) {
            out.commands.push(DrawCmd::Custom {
                tag,
                rect,
                element: self.id_at(index),
            });
        }
        if own_visible {
            self.paint_text(index, logical, opacity, metrics, out);
        }

        // Children, lowest z-index first; within one z-index, document
        // order. One pass per distinct z.
        let inner = (offset.0 - el.scroll.0, offset.1 - el.scroll.1);
        let mut floor = i32::from(i16::MIN) - 1;
        loop {
            let mut layer: Option<i32> = None;
            for child in &el.children {
                let z = i32::from(self.els[child.index as usize].c_layout.z_index);
                if z > floor && layer.is_none_or(|best| z < best) {
                    layer = Some(z);
                }
            }
            let Some(layer) = layer else {
                break;
            };
            for child in &el.children {
                if i32::from(self.els[child.index as usize].c_layout.z_index) == layer {
                    self.paint(child.index, inner, opacity, cull, metrics, out, depth + 1);
                }
            }
            floor = layer;
        }
        if clips {
            out.commands.push(DrawCmd::PopClip);
        }

        if el.kind == WidgetKind::ScrollView {
            let (vertical, horizontal) = self.scroll_bars(index);
            let bar = self.scrollbar_style();
            for thumb in [vertical, horizontal].into_iter().flatten() {
                out.commands.push(DrawCmd::Plate {
                    rect: snap(thumb.translated(offset.0, offset.1), scale),
                    radius: Corners::all(bar.radius * scale),
                    fill: Fill::Solid(bar.color.faded(opacity)),
                    border: Border::default(),
                    shadow: Shadow::default(),
                });
            }
        }
        if transformed {
            out.commands.push(DrawCmd::PopTransform);
        }
    }

    fn paint_text(
        &self,
        index: u32,
        logical: Rect,
        opacity: Fixed,
        metrics: &dyn TextMetrics,
        out: &mut DrawList,
    ) {
        let el = &self.els[index as usize];
        let Some(content) = &el.text else {
            return;
        };
        let scale = self.scale;
        let style = el.text_style;
        let color = el.shown.text.color.faded(opacity);
        let halo = el.shown.text.halo.faded(opacity);
        let text_scale = self.text_scale * el.text_fit;
        let size = style.size * text_scale;
        let inner = logical.inset(el.c_layout.padding);
        let shaper = Shaper {
            metrics,
            style: super::TextStyle { size, ..style },
            text_scale,
            spans: &content.spans,
        };
        let mut origin_x = inner.x;
        let top = inner.y + el.text_offset;

        if let Widget::TextInput(state) = &el.widget {
            origin_x -= state.scroll;
            let line_height = metrics.line_height(style.font, size);
            let focused = self.focus == Some(self.id_at(index));
            if content.plain.is_empty() && !focused {
                let range = out.push_text(&state.placeholder);
                out.commands.push(DrawCmd::Text {
                    x: fx::round(inner.x * scale),
                    y: fx::round(top * scale),
                    text: range,
                    font: style.font,
                    size: size * scale,
                    color: self.tokens.text_muted.faded(opacity),
                    bold: false,
                    halo: Color::TRANSPARENT,
                });
            }
            if focused {
                let (from, to) = (
                    state.caret_x.min(state.anchor_x),
                    state.caret_x.max(state.anchor_x),
                );
                if to > from {
                    out.commands.push(DrawCmd::Plate {
                        rect: snap(
                            Rect::new(origin_x + from, top, to - from, line_height),
                            scale,
                        ),
                        radius: Corners::ZERO,
                        fill: Fill::Solid(self.tokens.primary.with_alpha(110).faded(opacity)),
                        border: Border::default(),
                        shadow: Shadow::default(),
                    });
                }
                // The caret is solid while the field is being edited and
                // blinks once a second after.
                let phase = state.blink - fx::floor(state.blink);
                if state.blink < Fixed::ONE || phase < fx::ratio(1, 2) {
                    let width = (Fixed::ONE / scale).max(fx::ratio(3, 2));
                    out.commands.push(DrawCmd::Plate {
                        rect: snap(
                            Rect::new(origin_x + state.caret_x, top, width, line_height),
                            scale,
                        ),
                        radius: Corners::ZERO,
                        fill: Fill::Solid(self.tokens.text.faded(opacity)),
                        border: Border::default(),
                        shadow: Shadow::default(),
                    });
                }
            }
        }

        let mut budget = content.reveal;
        for line in &el.lines {
            let Some(text) = content.plain.get(line.start as usize..line.end as usize) else {
                continue;
            };
            let line_size = {
                let mut tallest = size;
                for span in &content.spans {
                    if span.start < line.end && span.end > line.start {
                        tallest = tallest.max(span.size.map_or(size, |own| own * text_scale));
                    }
                }
                tallest
            };
            let baseline = metrics.ascent(style.font, line_size);
            let mut pen = origin_x + line.x;
            // Split the line where the inline style changes.
            let mut run_start = line.start;
            let emit = |from: u32,
                        to: u32,
                        pen: &mut Fixed,
                        budget: &mut Option<u32>,
                        out: &mut DrawList| {
                let Some(mut run) = content.plain.get(from as usize..to as usize) else {
                    return;
                };
                let width = shaper.width(&content.plain, from, to);
                if let Some(left) = budget {
                    let chars = u32::try_from(run.chars().count()).unwrap_or(u32::MAX);
                    if *left < chars {
                        let cut = run
                            .char_indices()
                            .nth(*left as usize)
                            .map_or(run.len(), |(at, _)| at);
                        run = &run[..cut];
                    }
                    *left = left.saturating_sub(chars);
                }
                let span = span_at(&content.spans, from);
                let run_size = span
                    .and_then(|span| span.size)
                    .map_or(size, |own| own * text_scale);
                if let Some(id) = span.and_then(|span| span.image) {
                    // An inline image: one em square, centred on the
                    // line's ink between ascent and descent.
                    if !run.is_empty() {
                        let ascent = metrics.ascent(style.font, run_size);
                        let descent = metrics.descent(style.font, run_size);
                        let middle =
                            top + line.y + baseline + (descent - ascent) / Fixed::from_int(2);
                        out.commands.push(DrawCmd::Image {
                            rect: snap(
                                Rect::new(
                                    *pen + run_size / Fixed::from_int(12),
                                    middle - run_size / Fixed::from_int(2),
                                    run_size,
                                    run_size,
                                ),
                                scale,
                            ),
                            radius: Corners::ZERO,
                            image: Image {
                                tint: Color::WHITE.faded(opacity),
                                ..Image::new(id, 0, 0)
                            },
                            scale,
                        });
                    }
                    *pen += width;
                    return;
                }
                if !run.is_empty() {
                    let ink = span
                        .and_then(|span| span.color)
                        .map_or(color, |own| own.faded(opacity));
                    let baseline_y = fx::round((top + line.y + baseline) * scale);
                    // With no slanted face assumed, slanted text is the
                    // upright face sheared about its baseline.
                    let slanted = span.is_some_and(|span| span.italic);
                    if slanted {
                        let lean = fx::ratio(1, 5);
                        out.commands.push(DrawCmd::PushTransform {
                            matrix: [
                                Fixed::ONE,
                                Fixed::ZERO,
                                -lean,
                                Fixed::ONE,
                                lean * baseline_y,
                                Fixed::ZERO,
                            ],
                        });
                    }
                    let range = out.push_text(run);
                    out.commands.push(DrawCmd::Text {
                        x: fx::round(*pen * scale),
                        y: fx::round(
                            (top + line.y + baseline - metrics.ascent(style.font, run_size))
                                * scale,
                        ),
                        text: range,
                        font: style.font,
                        size: run_size * scale,
                        color: ink,
                        bold: style.bold || span.is_some_and(|span| span.bold),
                        halo,
                    });
                    if slanted {
                        out.commands.push(DrawCmd::PopTransform);
                    }
                    // Underline and strike-through: a rule one fourteenth
                    // of the size thick, under or through the run.
                    let thickness =
                        fx::round(run_size * scale / Fixed::from_int(14)).max(Fixed::ONE);
                    let shown = if run.len() == (to - from) as usize {
                        width
                    } else {
                        shaper.width(
                            &content.plain,
                            from,
                            from + u32::try_from(run.len()).unwrap_or(0),
                        )
                    };
                    let mut rule = |y: Fixed| {
                        out.commands.push(DrawCmd::Plate {
                            rect: Rect::new(
                                fx::round(*pen * scale),
                                y,
                                fx::round(shown * scale),
                                thickness,
                            ),
                            radius: Corners::ZERO,
                            fill: Fill::Solid(ink),
                            border: Border::default(),
                            shadow: Shadow::default(),
                        });
                    };
                    if span.is_some_and(|span| span.underline) {
                        rule(baseline_y + thickness);
                    }
                    if span.is_some_and(|span| span.strike) {
                        rule(
                            baseline_y
                                - fx::round(
                                    metrics.ascent(style.font, run_size) * scale
                                        / Fixed::from_int(3),
                                ),
                        );
                    }
                }
                *pen += width;
            };
            if content.spans.is_empty() {
                emit(line.start, line.end, &mut pen, &mut budget, out);
            } else {
                for (offset, _) in text.char_indices() {
                    let at = line.start + u32::try_from(offset).unwrap_or(0);
                    let boundary = content
                        .spans
                        .iter()
                        .any(|span| span.start == at || span.end == at);
                    if boundary && at > run_start {
                        emit(run_start, at, &mut pen, &mut budget, out);
                        run_start = at;
                    }
                }
                emit(run_start, line.end, &mut pen, &mut budget, out);
            }
            if line.ellipsis && budget.is_none_or(|left| left > 0) {
                let range = out.push_text(ELLIPSIS);
                out.commands.push(DrawCmd::Text {
                    x: fx::round(pen * scale),
                    y: fx::round(
                        (top + line.y + baseline - metrics.ascent(style.font, size)) * scale,
                    ),
                    text: range,
                    font: style.font,
                    size: size * scale,
                    color,
                    bold: style.bold,
                    halo,
                });
            }
            // A newline is one revealed character too.
            if let Some(left) = &mut budget {
                *left = left.saturating_sub(1);
            }
        }
    }
}
