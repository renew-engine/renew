//! Text: the metrics trait real fonts implement, the built-in baked
//! face, inline markup, and greedy line breaking with ellipsis.
//!
//! Layout never rasterises. It asks a [`TextMetrics`] for advances in
//! `Fixed`, so the same font data gives the same line breaks on every
//! machine; a renderer that draws with the same font then lands every
//! glyph where layout believed it would.

use renew_fixed::Fixed;

use super::fx::{self, f};
use super::types::Color;

/// A font face the renderer knows by number. Zero is the default face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontId(pub u16);

/// Glyph measurements for layout, in logical pixels.
///
/// Implementations must be pure functions of their arguments: layout
/// is deterministic exactly as far as this trait is.
pub trait TextMetrics {
    /// How far the pen moves after `ch` at `size` pixels per em.
    fn advance(&self, font: FontId, size: Fixed, ch: char) -> Fixed;

    /// Adjustment to the advance of `left` when `right` follows it.
    fn kerning(&self, _font: FontId, _size: Fixed, _left: char, _right: char) -> Fixed {
        Fixed::ZERO
    }

    /// Distance from the top of a line to its baseline.
    fn ascent(&self, font: FontId, size: Fixed) -> Fixed;

    /// Distance from the baseline to the bottom of a line.
    fn descent(&self, font: FontId, size: Fixed) -> Fixed;

    /// Distance between consecutive baselines.
    fn line_height(&self, font: FontId, size: Fixed) -> Fixed {
        self.ascent(font, size) + self.descent(font, size)
    }
}

/// The built-in face: the baked 13-pixel-em ASCII table, scaled
/// linearly to any size. Characters outside the table measure as the
/// question mark they draw as.
#[derive(Clone, Copy, Debug, Default)]
pub struct BakedMetrics;

/// The em size the baked advance table was measured at.
pub const BAKED_EM: i32 = 13;

impl TextMetrics for BakedMetrics {
    fn advance(&self, _font: FontId, size: Fixed, ch: char) -> Fixed {
        let baked = i32::try_from(crate::text::advance_of(ch)).unwrap_or(0);
        f(baked) * size / f(BAKED_EM)
    }

    fn ascent(&self, _font: FontId, size: Fixed) -> Fixed {
        size * f(12) / f(BAKED_EM)
    }

    fn descent(&self, _font: FontId, size: Fixed) -> Fixed {
        size * f(3) / f(BAKED_EM)
    }
}

/// Horizontal or vertical placement of text inside its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    /// Against the left or top edge.
    #[default]
    Start,
    /// Centred.
    Center,
    /// Against the right or bottom edge.
    End,
}

/// How an element's text is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextStyle {
    /// The face. Inherited from the parent unless set.
    pub font: FontId,
    /// Pixels per em, before the interface's text scale. Inherited.
    pub size: Fixed,
    /// Ink colour. Inherited.
    pub color: Color,
    /// Whether the bold face is asked for. Inherited.
    pub bold: bool,
    /// Horizontal placement of each line.
    pub align: TextAlign,
    /// Vertical placement of the block of lines.
    pub valign: TextAlign,
    /// Whether lines break at the box's width.
    pub wrap: bool,
    /// Whether text that does not fit ends in an ellipsis.
    pub ellipsis: bool,
    /// The most lines shown; zero is no limit.
    pub max_lines: u16,
    /// Whether text too large for its box is set smaller — down to
    /// two fifths of its size — until it fits: for labels whose
    /// translations vary in length.
    pub fit: bool,
    /// Line height multiplier; one is the face's own.
    pub line_spacing: Fixed,
    /// A one-pixel halo in this colour behind the ink, for text over
    /// the world with no plate. Transparent draws none.
    pub halo: Color,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: FontId(0),
            size: f(16),
            color: Color::WHITE,
            bold: false,
            align: TextAlign::Start,
            valign: TextAlign::Start,
            wrap: false,
            ellipsis: false,
            max_lines: 0,
            fit: false,
            line_spacing: Fixed::ONE,
            halo: Color::TRANSPARENT,
        }
    }
}

/// One run of inline styling over the plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    /// First byte of the run in the plain text.
    pub start: u32,
    /// One past the last byte.
    pub end: u32,
    /// Colour override.
    pub color: Option<Color>,
    /// Size override, pixels per em.
    pub size: Option<Fixed>,
    /// Bold override.
    pub bold: bool,
    /// Slanted.
    pub italic: bool,
    /// A line under the run.
    pub underline: bool,
    /// A line through the run.
    pub strike: bool,
    /// An inline image standing in for the run's one placeholder
    /// character: a button glyph or an icon in a sentence.
    pub image: Option<super::types::ImageId>,
}

/// One laid-out line: a byte range of the plain text and where it sits
/// relative to the element's content box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineBox {
    /// First byte of the line.
    pub start: u32,
    /// One past the last byte drawn.
    pub end: u32,
    /// Left edge, relative to the content box.
    pub x: Fixed,
    /// Top edge, relative to the content box.
    pub y: Fixed,
    /// Advance width of the drawn range, ellipsis included.
    pub width: Fixed,
    /// Line height.
    pub height: Fixed,
    /// Whether an ellipsis follows the range.
    pub ellipsis: bool,
}

/// An element's text: what was authored, and what it parsed to.
#[derive(Clone, Debug, Default)]
pub(crate) struct TextContent {
    /// The localisation key the text came from, if any.
    pub key: Option<String>,
    /// The text with markup removed.
    pub plain: String,
    /// Inline style runs, in order, not overlapping.
    pub spans: Vec<Span>,
    /// The most characters drawn, for a typewriter reveal.
    pub reveal: Option<u32>,
}

/// The three dots an ellipsis is drawn as; the baked face is ASCII.
pub(crate) const ELLIPSIS: &str = "...";

/// Parse inline markup into plain text and style runs.
///
/// `[b]`, `[i]`, `[u]`, `[s]` (bold, slanted, underlined, struck
/// through), `[color=#rrggbb]..[/color]`, `[size=N]..[/size]`,
/// `[img=N]` (image `N` inline, one em square); `[[` is a literal
/// bracket. Anything unrecognised is kept as written, so
/// plain text with brackets in it survives.
pub(crate) fn parse_markup(source: &str, plain: &mut String, spans: &mut Vec<Span>) {
    plain.clear();
    spans.clear();
    // Open counts of [b], [i], [u] and [s], in that order.
    let mut marks = [0u32; 4];
    // Colours and sizes nest; the stacks are fixed arrays so parsing
    // never allocates. Nesting past their depth keeps counting, so the
    // closing tags still pair up, and shows the deepest stored value.
    let mut colors = Stack::new(Color::TRANSPARENT);
    let mut sizes = Stack::new(Fixed::ZERO);
    let mut run_start = 0u32;
    let mut rest = source;
    let flush = |plain: &String,
                 spans: &mut Vec<Span>,
                 run_start: &mut u32,
                 marks: &[u32; 4],
                 colors: &Stack<Color>,
                 sizes: &Stack<Fixed>| {
        let end = u32::try_from(plain.len()).unwrap_or(u32::MAX);
        let marked = marks.iter().any(|open| *open > 0);
        if end > *run_start && (marked || colors.top().is_some() || sizes.top().is_some()) {
            spans.push(Span {
                start: *run_start,
                end,
                color: colors.top(),
                size: sizes.top(),
                bold: marks[0] > 0,
                italic: marks[1] > 0,
                underline: marks[2] > 0,
                strike: marks[3] > 0,
                image: None,
            });
        }
        *run_start = end;
    };
    let mark_of = |tag: &str| match tag {
        "b" => Some(0),
        "i" => Some(1),
        "u" => Some(2),
        "s" => Some(3),
        _ => None,
    };
    while let Some(open) = rest.find('[') {
        plain.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(stripped) = after.strip_prefix('[') {
            plain.push('[');
            rest = stripped;
            continue;
        }
        let Some(close) = after.find(']') else {
            plain.push('[');
            rest = after;
            continue;
        };
        let tag = &after[..close];
        let closing = tag.strip_prefix('/');
        let recognised = mark_of(closing.unwrap_or(tag)).is_some()
            || matches!(tag, "/color" | "/size")
            || tag.strip_prefix("color=").and_then(parse_color).is_some()
            || tag.strip_prefix("size=").and_then(parse_size).is_some()
            || tag.strip_prefix("img=").and_then(parse_image).is_some();
        if !recognised {
            plain.push('[');
            rest = after;
            continue;
        }
        flush(plain, spans, &mut run_start, &marks, &colors, &sizes);
        if let Some(mark) = mark_of(closing.unwrap_or(tag)) {
            marks[mark] = if closing.is_some() {
                marks[mark].saturating_sub(1)
            } else {
                marks[mark] + 1
            };
        } else if tag == "/color" {
            colors.pop();
        } else if tag == "/size" {
            sizes.pop();
        } else if let Some(color) = tag.strip_prefix("color=").and_then(parse_color) {
            colors.push(color);
        } else if let Some(size) = tag.strip_prefix("size=").and_then(parse_size) {
            sizes.push(size);
        } else if let Some(image) = tag.strip_prefix("img=").and_then(parse_image) {
            // One placeholder character carries the image through
            // wrapping and measuring like any other glyph.
            let start = u32::try_from(plain.len()).unwrap_or(u32::MAX);
            plain.push(INLINE_IMAGE);
            let end = u32::try_from(plain.len()).unwrap_or(u32::MAX);
            spans.push(Span {
                start,
                end,
                color: colors.top(),
                size: sizes.top(),
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                image: Some(image),
            });
            run_start = end;
        }
        rest = &after[close + 1..];
    }
    plain.push_str(rest);
    flush(plain, spans, &mut run_start, &marks, &colors, &sizes);
}

/// A small fixed stack for nested markup values.
struct Stack<T: Copy> {
    values: [T; 8],
    depth: usize,
}

impl<T: Copy> Stack<T> {
    fn new(fill: T) -> Self {
        Self {
            values: [fill; 8],
            depth: 0,
        }
    }

    fn push(&mut self, value: T) {
        if let Some(slot) = self.values.get_mut(self.depth) {
            *slot = value;
        }
        self.depth = self.depth.saturating_add(1);
    }

    fn pop(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn top(&self) -> Option<T> {
        (self.depth > 0).then(|| self.values[self.depth.min(self.values.len()) - 1])
    }
}

/// Text made safe to pass where markup is read: every `[` doubled, so
/// nothing in it is taken for a tag. For names and other text that
/// comes from players or data.
#[must_use]
pub fn escape_markup(text: &str) -> String {
    text.replace('[', "[[")
}

/// Whether `ch` continues the cluster the character before it began:
/// combining marks, variation selectors, emoji modifiers and tag
/// characters.
fn extends_cluster(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0020..=0xE007F
    )
}

/// The byte offset just past the cluster that starts at `at`: what one
/// press of Right or Delete steps over.
///
/// A cluster is a character with its combining marks, variation
/// selectors and emoji modifiers, anything joined to it by a zero-width
/// joiner, and the second of a pair of regional indicators (a flag).
/// This is a practical subset of the Unicode grapheme rules, enough
/// that no caret lands inside an accented letter, a flag or a joined
/// emoji.
pub(crate) fn next_cluster(text: &str, at: u32) -> u32 {
    const JOINER: char = '\u{200d}';
    let total = u32::try_from(text.len()).unwrap_or(u32::MAX);
    let Some(rest) = text.get(at as usize..) else {
        return total;
    };
    let mut chars = rest.chars().peekable();
    let Some(first) = chars.next() else {
        return total;
    };
    let width = |ch: char| u32::try_from(ch.len_utf8()).unwrap_or(1);
    let regional = |ch: char| (0x1F1E6..=0x1F1FF).contains(&u32::from(ch));
    let mut end = at + width(first);
    if regional(first)
        && let Some(second) = chars.peek().copied().filter(|ch| regional(*ch))
    {
        end += width(second);
        chars.next();
    }
    while let Some(ch) = chars.peek().copied() {
        if ch == JOINER {
            end += width(ch);
            chars.next();
            if let Some(joined) = chars.next() {
                end += width(joined);
            }
        } else if extends_cluster(ch) {
            end += width(ch);
            chars.next();
        } else {
            break;
        }
    }
    end.min(total)
}

/// The byte offset where the cluster before `at` starts: what one press
/// of Left or Backspace steps over.
pub(crate) fn previous_cluster(text: &str, at: u32) -> u32 {
    let mut start = 0;
    loop {
        let next = next_cluster(text, start);
        if next >= at || next <= start {
            return start;
        }
        start = next;
    }
}

/// `#rrggbb` or `#rrggbbaa`.
fn parse_color(text: &str) -> Option<Color> {
    let digits = text.strip_prefix('#')?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(Color::hex(value)),
        8 => Some(Color::hex(value >> 8).with_alpha((value & 0xff) as u8)),
        _ => None,
    }
}

/// An image id: a whole number.
fn parse_image(text: &str) -> Option<super::types::ImageId> {
    text.parse().ok().map(super::types::ImageId)
}

/// The character an inline image occupies in the plain text.
pub(crate) const INLINE_IMAGE: char = '\u{fffc}';

/// A whole number of pixels between 1 and 512.
fn parse_size(text: &str) -> Option<Fixed> {
    let value: i32 = text.parse().ok()?;
    (1..=512).contains(&value).then(|| f(value))
}

/// The inline style in force at byte `at`.
pub(crate) fn span_at(spans: &[Span], at: u32) -> Option<&Span> {
    spans.iter().find(|span| at >= span.start && at < span.end)
}

/// Measurement context for one block of text.
pub(crate) struct Shaper<'a> {
    /// Where advances come from.
    pub metrics: &'a dyn TextMetrics,
    /// The resolved style, size already multiplied by the text scale.
    pub style: TextStyle,
    /// Multiplier applied to span size overrides.
    pub text_scale: Fixed,
    /// Inline runs over the text.
    pub spans: &'a [Span],
}

impl Shaper<'_> {
    /// The size in force at byte `at`.
    pub(crate) fn size_at(&self, at: u32) -> Fixed {
        span_at(self.spans, at)
            .and_then(|span| span.size)
            .map_or(self.style.size, |size| size * self.text_scale)
    }

    /// The advance of `ch` at byte `at`, kerned against `next`.
    fn advance(&self, at: u32, ch: char, next: Option<char>) -> Fixed {
        let size = self.size_at(at);
        if ch == INLINE_IMAGE && span_at(self.spans, at).is_some_and(|span| span.image.is_some()) {
            // An inline image is a square one em wide, a little air
            // either side.
            return size + size / f(6);
        }
        let mut advance = self.metrics.advance(self.style.font, size, ch);
        if let Some(next) = next {
            advance += self.metrics.kerning(self.style.font, size, ch, next);
        }
        advance
    }

    /// The advance width of `text[start..end]`.
    pub(crate) fn width(&self, text: &str, start: u32, end: u32) -> Fixed {
        let Some(slice) = text.get(start as usize..end as usize) else {
            return Fixed::ZERO;
        };
        let mut total = Fixed::ZERO;
        let mut chars = slice.char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            let at = start + u32::try_from(offset).unwrap_or(0);
            total += self.advance(at, ch, chars.peek().map(|&(_, next)| next));
        }
        total
    }

    /// The byte offset in `text[start..end]` whose leading edge is
    /// nearest to `x` pixels from the start: where a click puts a caret.
    pub(crate) fn offset_at(&self, text: &str, start: u32, end: u32, x: Fixed) -> u32 {
        let Some(slice) = text.get(start as usize..end as usize) else {
            return start;
        };
        let mut pen = Fixed::ZERO;
        let mut chars = slice.char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            let at = start + u32::try_from(offset).unwrap_or(0);
            let advance = self.advance(at, ch, chars.peek().map(|&(_, next)| next));
            if x < pen + advance / f(2) {
                return at;
            }
            pen += advance;
        }
        end
    }

    /// The height of a line whose tallest run is `size`.
    fn line_height(&self, size: Fixed) -> Fixed {
        self.metrics.line_height(self.style.font, size) * self.style.line_spacing
    }

    /// The tallest size in `start..end`.
    fn tallest(&self, start: u32, end: u32) -> Fixed {
        let mut size = self.style.size;
        for span in self.spans {
            if span.start < end
                && span.end > start
                && let Some(span_size) = span.size
            {
                size = size.max(span_size * self.text_scale);
            }
        }
        size
    }

    /// Break `text` into lines no wider than `max_width` and write them
    /// to `out`, top-left at the origin. Returns the block's width and
    /// height.
    ///
    /// Lines break after spaces; a word wider than the whole line
    /// breaks between characters; a newline always breaks. When the
    /// style asks for an ellipsis, a line that still does not fit — or
    /// the last line allowed by `max_lines` when more text follows — is
    /// cut and marked.
    pub(crate) fn layout(
        &self,
        text: &str,
        max_width: Option<Fixed>,
        out: &mut Vec<LineBox>,
    ) -> (Fixed, Fixed) {
        out.clear();
        let wrap_at = if self.style.wrap { max_width } else { None };
        let total = u32::try_from(text.len()).unwrap_or(u32::MAX);
        let mut line_start = 0u32;
        let mut cursor = 0u32;
        let mut pen = Fixed::ZERO;
        // The last place this line may break: (byte after the space,
        // width up to and excluding the space).
        let mut last_break: Option<(u32, u32, Fixed)> = None;
        let mut chars = text.char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            let at = u32::try_from(offset).unwrap_or(u32::MAX);
            let after = at + u32::try_from(ch.len_utf8()).unwrap_or(1);
            if ch == '\n' {
                out.push(LineBox {
                    start: line_start,
                    end: at,
                    width: pen,
                    ..LineBox::default()
                });
                line_start = after;
                cursor = after;
                pen = Fixed::ZERO;
                last_break = None;
                continue;
            }
            let advance = self.advance(at, ch, chars.peek().map(|&(_, next)| next));
            if let Some(limit) = wrap_at
                && pen + advance > limit
                && at > line_start
                && ch != ' '
            {
                if let Some((break_end, resume, width)) = last_break {
                    out.push(LineBox {
                        start: line_start,
                        end: break_end,
                        width,
                        ..LineBox::default()
                    });
                    line_start = resume;
                    pen = self.width(text, resume, at);
                } else {
                    out.push(LineBox {
                        start: line_start,
                        end: at,
                        width: pen,
                        ..LineBox::default()
                    });
                    line_start = at;
                    pen = Fixed::ZERO;
                }
                last_break = None;
            }
            if ch == ' ' {
                last_break = Some((at, after, pen));
            }
            pen += advance;
            cursor = after;
        }
        if cursor > line_start || out.is_empty() || text.ends_with('\n') {
            out.push(LineBox {
                start: line_start,
                end: total,
                width: pen,
                ..LineBox::default()
            });
        }

        // The line limit, then the ellipsis on whatever still overflows.
        let limit = usize::from(self.style.max_lines);
        let mut cut_short = false;
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
            cut_short = true;
        }
        if self.style.ellipsis {
            let last = out.len().saturating_sub(1);
            for (index, line) in out.iter_mut().enumerate() {
                let overflows = max_width.is_some_and(|limit| line.width > limit);
                let forced = cut_short && index == last;
                if overflows || forced {
                    self.ellipsize(text, line, max_width);
                }
            }
        }

        let mut width = Fixed::ZERO;
        let mut y = Fixed::ZERO;
        for line in out.iter_mut() {
            line.y = y;
            line.height = self.line_height(self.tallest(line.start, line.end.max(line.start + 1)));
            y += line.height;
            width = width.max(line.width);
        }
        for line in out.iter_mut() {
            let space = max_width.unwrap_or(width) - line.width;
            line.x = match self.style.align {
                TextAlign::Start => Fixed::ZERO,
                TextAlign::Center => fx::floor(space / f(2)),
                TextAlign::End => space,
            };
        }
        (width, y)
    }

    /// Cut `line` so it and an ellipsis fit in `max_width`.
    fn ellipsize(&self, text: &str, line: &mut LineBox, max_width: Option<Fixed>) {
        let dots = self
            .metrics
            .advance(self.style.font, self.size_at(line.start), '.')
            * f(3);
        line.ellipsis = true;
        let Some(limit) = max_width else {
            line.width += dots;
            return;
        };
        let Some(slice) = text.get(line.start as usize..line.end as usize) else {
            return;
        };
        let mut pen = Fixed::ZERO;
        let mut end = line.start;
        for (offset, ch) in slice.char_indices() {
            let at = line.start + u32::try_from(offset).unwrap_or(0);
            let advance = self.advance(at, ch, None);
            if pen + advance + dots > limit {
                break;
            }
            pen += advance;
            end = at + u32::try_from(ch.len_utf8()).unwrap_or(1);
        }
        line.end = end;
        line.width = pen + dots;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaper(style: TextStyle) -> Shaper<'static> {
        Shaper {
            metrics: &BakedMetrics,
            style,
            text_scale: Fixed::ONE,
            spans: &[],
        }
    }

    #[test]
    fn markup_strips_tags_and_keeps_stray_brackets() {
        let mut plain = String::new();
        let mut spans = Vec::new();
        parse_markup(
            "a [b]bold[/b] [x] [[ok] [color=#ff0000]red[/color]",
            &mut plain,
            &mut spans,
        );
        assert_eq!(plain, "a bold [x] [ok] red");
        assert_eq!(spans.len(), 2);
        assert!(spans[0].bold);
        assert_eq!(
            &plain[spans[0].start as usize..spans[0].end as usize],
            "bold"
        );
        assert_eq!(spans[1].color, Some(Color::rgb(255, 0, 0)));
    }

    #[test]
    fn wrapping_breaks_at_spaces_and_never_exceeds_the_width() {
        let style = TextStyle {
            size: f(13),
            wrap: true,
            ..TextStyle::default()
        };
        let shaper = shaper(style);
        let text = "the quick brown fox jumps over the lazy dog";
        let mut lines = Vec::new();
        let (width, height) = shaper.layout(text, Some(f(80)), &mut lines);
        assert!(lines.len() > 2);
        assert!(width <= f(80));
        assert_eq!(height, f(15) * f(i32::try_from(lines.len()).unwrap()));
        for line in &lines {
            assert!(line.width <= f(80));
            assert!(!text[line.start as usize..line.end as usize].starts_with(' '));
        }
        // Every word survives.
        let rebuilt: Vec<&str> = lines
            .iter()
            .map(|line| &text[line.start as usize..line.end as usize])
            .collect();
        assert_eq!(rebuilt.join(" "), text);
    }

    #[test]
    fn an_overflowing_single_line_is_cut_to_an_ellipsis() {
        let style = TextStyle {
            size: f(13),
            ellipsis: true,
            ..TextStyle::default()
        };
        let shaper = shaper(style);
        let mut lines = Vec::new();
        shaper.layout("a rather long label", Some(f(60)), &mut lines);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ellipsis);
        assert!(lines[0].width <= f(60));
        assert!(lines[0].end < 19);
    }

    #[test]
    fn a_click_lands_on_the_nearest_character_edge() {
        let shaper = shaper(TextStyle {
            size: f(13),
            ..TextStyle::default()
        });
        // "ab": a is 7 wide, b is 7 wide at the baked size.
        assert_eq!(shaper.offset_at("ab", 0, 2, f(1)), 0);
        assert_eq!(shaper.offset_at("ab", 0, 2, f(5)), 1);
        assert_eq!(shaper.offset_at("ab", 0, 2, f(30)), 2);
    }

    #[test]
    fn an_unclosed_bracket_is_kept_as_text() {
        let mut plain = String::new();
        let mut spans = Vec::new();
        parse_markup("a [b and no close", &mut plain, &mut spans);
        assert_eq!(plain, "a [b and no close");
        assert_eq!(spans.first(), None);
    }

    #[test]
    fn colour_tags_nest_to_a_limit_and_take_alpha() {
        let mut plain = String::new();
        let mut spans = Vec::new();
        let mut source = String::new();
        for _ in 0..40 {
            source.push_str("[color=#00ff00]");
        }
        source.push_str("x[color=#11223344]y");
        parse_markup(&source, &mut plain, &mut spans);
        assert_eq!(plain, "xy");
        // The stack is full: the over-deep tag is not recorded, and the
        // innermost recorded colour keeps painting.
        let last = spans.last().expect("a span for y");
        assert_eq!(last.color, Some(Color::rgb(0, 255, 0)));
        // Closing every tag, recorded or not, balances out to no colour.
        let mut plain = String::new();
        let mut spans = Vec::new();
        let mut source = String::new();
        for _ in 0..41 {
            source.push_str("[color=#00ff00]");
        }
        for _ in 0..41 {
            source.push_str("[/color]");
        }
        source.push('z');
        parse_markup(&source, &mut plain, &mut spans);
        assert_eq!(plain, "z");
        assert!(spans.iter().all(|span| span.color.is_none()));
        // Eight digits carry alpha.
        let mut plain = String::new();
        let mut spans = Vec::new();
        parse_markup("[color=#11223344]y", &mut plain, &mut spans);
        assert_eq!(spans[0].color, Some(Color::rgba(0x11, 0x22, 0x33, 0x44)));
        // Seven digits is neither form.
        let mut plain = String::new();
        let mut spans = Vec::new();
        parse_markup("[color=#1234567]z", &mut plain, &mut spans);
        assert_eq!(plain, "[color=#1234567]z");
    }

    #[test]
    fn carets_step_over_whole_clusters_and_out_of_range_offsets_clamp() {
        let flag = "\u{1F1E9}\u{1F1EA}";
        assert_eq!(next_cluster(flag, 0), 8, "a flag is one step");
        let family = "\u{1F469}\u{200d}\u{1F469}x";
        assert_eq!(next_cluster(family, 0), 11, "joined emoji are one step");
        let dangling = "a\u{200d}";
        assert_eq!(
            next_cluster(dangling, 0),
            4,
            "a joiner at the end joins nothing"
        );
        assert_eq!(
            next_cluster("abc", 3),
            3,
            "at the end there is nowhere to go"
        );
        assert_eq!(next_cluster("abc", 99), 3);
        assert_eq!(
            next_cluster("\u{e9}", 1),
            2,
            "inside a character clamps to the end"
        );
        assert_eq!(previous_cluster(flag, 8), 0);
    }

    #[test]
    fn newlines_break_lines_and_the_line_limit_ends_in_an_ellipsis() {
        let style = TextStyle {
            size: f(13),
            ellipsis: true,
            max_lines: 2,
            ..TextStyle::default()
        };
        let shaper = shaper(style);
        let mut lines = Vec::new();
        shaper.layout("one\ntwo\nthree", None, &mut lines);
        assert_eq!(lines.len(), 2);
        assert!(!lines[0].ellipsis);
        assert!(lines[1].ellipsis, "the cut line says it was cut");
        let plain = shaper.layout("a\nb", None, &mut Vec::new());
        assert_eq!(plain.1, f(30));
    }

    #[test]
    fn lines_align_to_the_end_of_the_available_width() {
        let style = TextStyle {
            size: f(13),
            align: TextAlign::End,
            ..TextStyle::default()
        };
        let shaper = shaper(style);
        let mut lines = Vec::new();
        shaper.layout("ab", Some(f(100)), &mut lines);
        assert_eq!(lines[0].x, f(100) - lines[0].width);
    }

    #[test]
    fn width_and_click_offsets_ignore_ranges_outside_the_text() {
        let shaper = shaper(TextStyle {
            size: f(13),
            ..TextStyle::default()
        });
        assert_eq!(shaper.width("ab", 1, 9), Fixed::ZERO);
        assert_eq!(shaper.offset_at("ab", 1, 9, f(5)), 1);
    }
}
