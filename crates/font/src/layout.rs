//! Text layout: UTF-8 text to positioned glyphs, lines, decorations, quads
//! and caret geometry.
//!
//! Left-to-right text only. Glyphs come out in the order of the text, one
//! per character (or per ligature), whitespace included, so that carets and
//! hit testing have something to stand on.

use core::ops::Range;

use crate::atlas::{AtlasMode, GlyphAtlas, GlyphKey};
use crate::face::{Face, GlyphId};
use crate::library::{FaceId, FontLibrary};

/// How a stretch of text looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// The face; missing glyphs fall back through the library's chains.
    pub face: FaceId,
    /// Pixels per em. Held to 0..=4096; a value that is not finite counts
    /// as 0.
    pub size: f32,
    /// Linear RGBA, handed through to the quads untouched.
    pub color: [f32; 4],
    /// Draw a line under the text.
    pub underline: bool,
    /// Draw a line through the text.
    pub strikethrough: bool,
    /// Extra pixels after every glyph (negative tightens). Held to a
    /// million either way; a value that is not finite counts as 0.
    pub letter_spacing: f32,
    /// Extra pixels added to every space, with the same limits.
    pub word_spacing: f32,
}

impl TextStyle {
    /// Opaque white text in `face` at `size` pixels per em, no decoration.
    #[must_use]
    pub const fn new(face: FaceId, size: f32) -> Self {
        Self {
            face,
            size,
            color: [1.0, 1.0, 1.0, 1.0],
            underline: false,
            strikethrough: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
        }
    }

    /// The same style in another colour (linear RGBA).
    #[must_use]
    pub const fn color(mut self, color: [f32; 4]) -> Self {
        self.color = color;
        self
    }

    /// The same style, underlined or not.
    #[must_use]
    pub const fn underline(mut self, on: bool) -> Self {
        self.underline = on;
        self
    }

    /// The same style, struck through or not.
    #[must_use]
    pub const fn strikethrough(mut self, on: bool) -> Self {
        self.strikethrough = on;
        self
    }

    /// The same style with extra pixels after every glyph.
    #[must_use]
    pub const fn letter_spacing(mut self, px: f32) -> Self {
        self.letter_spacing = px;
        self
    }

    /// The same style with extra pixels added to every space.
    #[must_use]
    pub const fn word_spacing(mut self, px: f32) -> Self {
        self.word_spacing = px;
        self
    }
}

/// A piece of text in one style. Rich text is a slice of these; byte
/// indices then refer to the runs' texts joined end to end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextRun<'a> {
    /// The text.
    pub text: &'a str,
    /// Its style.
    pub style: TextStyle,
}

/// Horizontal placement of each line inside `max_width` (or, when that is
/// infinite, inside the widest line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Lines start at the left edge.
    #[default]
    Left,
    /// Lines are centred.
    Center,
    /// Lines end at the right edge.
    Right,
    /// Wrapped lines are stretched to the full width by widening their
    /// spaces; the last line of each paragraph stays left-aligned.
    Justify,
}

/// Vertical placement of the block inside `max_height` (ignored when infinite).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VerticalAlign {
    /// The first line starts at the top.
    #[default]
    Top,
    /// The block is centred.
    Middle,
    /// The last line ends at the bottom.
    Bottom,
}

/// Where lines may be broken to fit `max_width`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wrap {
    /// Only at line feeds.
    None,
    /// After spaces and hyphens and between CJK characters, keeping
    /// no-break spaces and closing punctuation attached; a word longer than
    /// the line is broken where it runs out of room.
    #[default]
    Word,
    /// Wherever the line runs out of room.
    Anywhere,
}

/// What happens to text that does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overflow {
    /// Nothing is cut by `max_height`, and unwrapped lines may run past
    /// `max_width`; only `max_lines` limits the text.
    #[default]
    Visible,
    /// Lines past `max_height` or `max_lines` and glyphs past `max_width`
    /// are dropped.
    Clip,
    /// As `Clip`, and the last visible line ends with an ellipsis.
    Ellipsis,
}

/// Everything about a layout that is not the text or its style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutOptions {
    /// Width of the box in pixels; `f32::INFINITY` (or a value that is not
    /// a number) for no limit; a negative width counts as 0.
    pub max_width: f32,
    /// Height of the box in pixels; `f32::INFINITY` for no limit.
    pub max_height: f32,
    /// Horizontal alignment.
    pub align: Align,
    /// Vertical alignment inside `max_height`.
    pub vertical_align: VerticalAlign,
    /// Line breaking rule.
    pub wrap: Wrap,
    /// Most lines laid out; 0 for no limit.
    pub max_lines: usize,
    /// What happens to text that does not fit.
    pub overflow: Overflow,
    /// Multiplier on each line's natural height (1.0 = the face's own).
    /// Held to 0..=10000; a value that is not finite counts as 1.
    pub line_spacing: f32,
    /// Extra pixels after every line that ends with a line feed. Held to a
    /// million either way; a value that is not finite counts as 0.
    pub paragraph_spacing: f32,
    /// Distance between tab stops, in advances of the space character. A
    /// tab has no width when this is not positive and finite.
    pub tab_width: f32,
    /// Apply pair kerning.
    pub kerning: bool,
    /// Apply standard ligatures.
    pub ligatures: bool,
    /// Round baselines and line starts to whole pixels, which keeps
    /// coverage-rendered text crisp.
    pub snap_to_pixels: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            max_width: f32::INFINITY,
            max_height: f32::INFINITY,
            align: Align::Left,
            vertical_align: VerticalAlign::Top,
            wrap: Wrap::Word,
            max_lines: 0,
            overflow: Overflow::Visible,
            line_spacing: 1.0,
            paragraph_spacing: 0.0,
            tab_width: 4.0,
            kerning: true,
            ligatures: true,
            snap_to_pixels: true,
        }
    }
}

/// What a laid-out glyph stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlyphKind {
    /// A character with (possibly) something to draw.
    #[default]
    Glyph,
    /// A space; nothing to draw, a place where lines may break.
    Space,
    /// A tab; its advance reaches the next tab stop.
    Tab,
    /// A line feed (or carriage return + line feed); zero width.
    Newline,
    /// An invisible character with no width.
    ZeroWidth,
    /// The ellipsis added where text was cut; covers no source bytes.
    Ellipsis,
}

/// One glyph of a layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    /// The face that draws it (a fallback face when the style's lacks it).
    pub face: FaceId,
    /// The glyph.
    pub glyph: GlyphId,
    /// Pen position, pixels from the layout's left edge.
    pub x: f32,
    /// Baseline, pixels from the layout's top edge.
    pub y: f32,
    /// Distance to the next pen position, spacing included.
    pub advance: f32,
    /// Pixels per em.
    pub size: f32,
    /// The style's colour.
    pub color: [f32; 4],
    /// First byte of the source text it covers.
    pub byte_start: u32,
    /// Number of source bytes it covers.
    pub byte_len: u32,
    /// The line it is on.
    pub line: u32,
    /// Index of the run (style) it came from.
    pub run: u16,
    /// Number of characters it covers; more than one for a ligature.
    pub chars: u8,
    /// What it stands for.
    pub kind: GlyphKind,
}

/// One line of a layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Its glyphs, as a range into [`TextLayout::glyphs`].
    pub glyphs: Range<u32>,
    /// The source bytes it covers, trailing spaces and line feed included.
    pub bytes: Range<u32>,
    /// Left edge after alignment.
    pub x: f32,
    /// Baseline, pixels from the layout's top edge.
    pub baseline: f32,
    /// Top of the line box.
    pub top: f32,
    /// Height of the line box (line spacing applied).
    pub height: f32,
    /// Width of the text, trailing spaces excluded.
    pub width: f32,
    /// Tallest ascent on the line.
    pub ascent: f32,
    /// Deepest descent on the line (positive).
    pub descent: f32,
    /// True when the line ends with a line feed rather than a wrap.
    pub hard_break: bool,
}

/// A solid bar: an underline, a strikethrough, or a selection rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Decoration {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// Linear RGBA.
    pub color: [f32; 4],
}

/// A textured rectangle ready to draw: pixels (y down) and atlas UVs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlyphQuad {
    /// Left edge.
    pub x0: f32,
    /// Top edge.
    pub y0: f32,
    /// Right edge.
    pub x1: f32,
    /// Bottom edge.
    pub y1: f32,
    /// U at the left edge.
    pub u0: f32,
    /// V at the top edge.
    pub v0: f32,
    /// U at the right edge.
    pub u1: f32,
    /// V at the bottom edge.
    pub v1: f32,
    /// Linear RGBA.
    pub color: [f32; 4],
    /// Distance-field atlases: screen pixels covered by the texel range
    /// 0..1, so `alpha = clamp((texel - 0.5) * distance_range + 0.5, 0, 1)`.
    /// Coverage atlases: 0, which means the texel itself is the alpha.
    /// Decoration bars follow their atlas: 0 in a coverage atlas, and in a
    /// distance-field atlas a range that makes the formula give 1.
    pub distance_range: f32,
}

/// Which of two places a caret index means when it falls on a line wrap,
/// where the end of one line and the start of the next share an index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Affinity {
    /// The start of the later line; anywhere but at a wrap, the only meaning.
    #[default]
    Downstream,
    /// The end of the earlier line.
    Upstream,
}

/// A place a caret can be: a byte index into the text and, for an index at
/// a line wrap, which side of the wrap. A bare `usize` converts to the
/// downstream position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaretPosition {
    /// Byte offset into the text, on a character boundary.
    pub index: usize,
    /// Which line the caret is drawn on when the index is at a wrap.
    pub affinity: Affinity,
}

impl From<usize> for CaretPosition {
    fn from(index: usize) -> Self {
        Self {
            index,
            affinity: Affinity::Downstream,
        }
    }
}

/// Where a text caret is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Caret {
    /// Horizontal position.
    pub x: f32,
    /// Top of the caret.
    pub top: f32,
    /// Height of the caret.
    pub height: f32,
    /// The line it is on.
    pub line: u32,
}

/// One shaped character or ligature, before lines exist.
#[derive(Clone, Copy, Debug)]
struct Item {
    face: FaceId,
    glyph: GlyphId,
    advance: f32,
    /// Kerning against the previous item; dropped at the start of a line.
    kern: f32,
    byte_start: u32,
    byte_len: u32,
    run: u16,
    chars: u8,
    kind: GlyphKind,
    /// A line may be broken before this item.
    break_before: bool,
    /// Soft hyphens: the advance of the hyphen shown when a line breaks
    /// here (the item's `face` and `glyph` are that hyphen's). 0 otherwise.
    hyphen: f32,
    /// A mark that rides on the character before it: no caret stops here.
    mark: bool,
}

/// Per-run values worked out once.
#[derive(Clone, Copy, Debug)]
struct RunInfo {
    style: TextStyle,
    ascent: f32,
    descent: f32,
    line_gap: f32,
    space_advance: f32,
    underline_offset: f32,
    underline_thickness: f32,
    strikeout_offset: f32,
    strikeout_thickness: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cut {
    None,
    Clip,
    Ellipsis,
}

/// A laid-out piece of text.
///
/// Keep one per text element and call [`TextLayout::layout`] again when the
/// text, style or box changes: the buffers are reused, so steady-state
/// layout does not allocate.
#[derive(Clone, Debug, Default)]
pub struct TextLayout {
    glyphs: Vec<PositionedGlyph>,
    lines: Vec<Line>,
    decorations: Vec<Decoration>,
    /// The line each decoration belongs to.
    decoration_lines: Vec<u32>,
    /// Indices (ascending) of the glyphs that are marks riding on the
    /// character before them: a caret never stops in front of one.
    marks: Vec<u32>,
    width: f32,
    height: f32,
    truncated: bool,
    /// A word longer than the line had to be broken in the middle.
    split_word: bool,
    text_len: u32,
    items: Vec<Item>,
    runs: Vec<RunInfo>,
}

fn is_break_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{205F}' | '\u{3000}')
}

fn is_glue(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{202F}' | '\u{2007}' | '\u{2011}' | '\u{2060}' | '\u{FEFF}'
    )
}

/// Characters that end a line: line feed, vertical tab, form feed, carriage
/// return, next line, line separator and paragraph separator.
fn is_line_feed(c: char) -> bool {
    matches!(
        c,
        '\n' | '\u{000B}' | '\u{000C}' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// Characters that are never drawn and take no room, whatever glyph a face
/// may hold for them: the code points Unicode marks as ignorable by default
/// (joiners, direction marks and isolates, variation selectors, tags, the
/// byte order mark, fillers) and the remaining control characters.
fn is_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    ) || (c.is_control() && c != '\t' && !is_line_feed(c))
}

/// A spacing or size as given, or 0 when it is not a finite number.
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// A spacing in pixels as given, held to a million pixels either way so
/// that positions stay finite however long the text, or 0 when it is not a
/// finite number.
fn sane_spacing(v: f32) -> f32 {
    finite_or_zero(v).clamp(-1.0e6, 1.0e6)
}

/// Characters that East Asian text breaks around.
fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{1100}'..='\u{11FF}' | '\u{2E80}'..='\u{303F}' | '\u{3040}'..='\u{30FF}' | '\u{3100}'..='\u{312F}'
        | '\u{3130}'..='\u{318F}' | '\u{31A0}'..='\u{31FF}' | '\u{3200}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'
        | '\u{A000}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7AF}' | '\u{F900}'..='\u{FAFF}' | '\u{FE30}'..='\u{FE4F}'
        | '\u{FF00}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}' | '\u{20000}'..='\u{3FFFD}')
}

/// Characters that may not start a line (closing punctuation, small kana).
fn no_break_before(c: char) -> bool {
    matches!(c,
        ',' | '.' | ':' | ';' | '!' | '?' | ')' | ']' | '}' | '%' | '\u{2019}' | '\u{201D}' | '\u{2026}'
        | '\u{3001}' | '\u{3002}' | '\u{3005}' | '\u{3009}' | '\u{300B}' | '\u{300D}' | '\u{300F}' | '\u{3011}'
        | '\u{3015}' | '\u{3017}' | '\u{3019}' | '\u{301B}' | '\u{301C}' | '\u{3041}' | '\u{3043}' | '\u{3045}'
        | '\u{3047}' | '\u{3049}' | '\u{3063}' | '\u{3083}' | '\u{3085}' | '\u{3087}' | '\u{308E}' | '\u{309B}'..='\u{309E}'
        | '\u{30A1}' | '\u{30A3}' | '\u{30A5}' | '\u{30A7}' | '\u{30A9}' | '\u{30C3}' | '\u{30E3}' | '\u{30E5}'
        | '\u{30E7}' | '\u{30EE}' | '\u{30FB}'..='\u{30FE}' | '\u{FF01}' | '\u{FF09}' | '\u{FF0C}' | '\u{FF0E}'
        | '\u{FF1A}' | '\u{FF1B}' | '\u{FF1F}' | '\u{FF3D}' | '\u{FF5D}' | '\u{FF60}')
}

/// Characters that may not end a line (opening punctuation).
fn no_break_after(c: char) -> bool {
    matches!(
        c,
        '(' | '['
            | '{'
            | '\u{2018}'
            | '\u{201C}'
            | '\u{3008}'
            | '\u{300A}'
            | '\u{300C}'
            | '\u{300E}'
            | '\u{3010}'
            | '\u{3014}'
            | '\u{3016}'
            | '\u{3018}'
            | '\u{301A}'
            | '\u{301D}'
            | '\u{FF08}'
            | '\u{FF3B}'
            | '\u{FF5B}'
            | '\u{FF5F}'
    )
}

/// May a line break between `prev` and `next`? `before` precedes `prev`.
fn break_between(before: char, prev: char, next: char) -> bool {
    if prev == '\u{200B}' || prev == '\u{00AD}' {
        return true;
    }
    if is_break_space(next) {
        return false;
    }
    if is_break_space(prev) {
        return true;
    }
    if is_glue(prev) || is_glue(next) {
        return false;
    }
    match prev {
        '-' | '\u{2010}' | '\u{2012}' | '\u{2013}' => {
            return before.is_alphanumeric() && next.is_alphabetic();
        }
        '\u{2014}' => return next.is_alphanumeric(),
        _ => {}
    }
    if is_cjk(prev) || is_cjk(next) {
        return !(no_break_before(next) || no_break_after(prev));
    }
    false
}

impl TextLayout {
    /// An empty layout.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Lays out `text` in one style.
    pub fn layout(
        &mut self,
        fonts: &FontLibrary,
        text: &str,
        style: &TextStyle,
        options: &LayoutOptions,
    ) {
        self.layout_runs(
            fonts,
            &[TextRun {
                text,
                style: *style,
            }],
            options,
        );
    }

    /// Lays out rich text: runs of text, each in its own style.
    ///
    /// A run whose face id is unknown to the library contributes no glyphs.
    pub fn layout_runs(
        &mut self,
        fonts: &FontLibrary,
        runs: &[TextRun<'_>],
        options: &LayoutOptions,
    ) {
        self.shape(fonts, runs, options);
        self.break_lines(fonts, options, options.max_lines);
        // Lines past the box's height: lay out again with the count that fits.
        if options.overflow != Overflow::Visible
            && options.max_height.is_finite()
            && self.lines.len() > 1
        {
            let first = self.lines.first().map_or(0.0, |l| l.top);
            let fit = self
                .lines
                .iter()
                .take_while(|l| l.top - first + l.height <= options.max_height + 0.01)
                .count()
                .max(1);
            if fit < self.lines.len() {
                self.break_lines(fonts, options, fit);
            }
        }
    }

    /// The glyphs in text order, whitespace included.
    #[must_use]
    pub fn glyphs(&self) -> &[PositionedGlyph] {
        &self.glyphs
    }

    /// The lines, top to bottom. Never empty after a layout: empty text has
    /// one empty line, so a caret has somewhere to be.
    #[must_use]
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Underline and strikethrough bars.
    #[must_use]
    pub fn decorations(&self) -> &[Decoration] {
        &self.decorations
    }

    /// Width of the widest line, trailing spaces excluded.
    #[must_use]
    pub fn width(&self) -> f32 {
        self.width
    }

    /// Height of all the lines together.
    #[must_use]
    pub fn height(&self) -> f32 {
        self.height
    }

    /// True when text was left out because of `max_lines`, `max_height` or
    /// an unwrapped line longer than `max_width`.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Pass 1: characters to items (glyph, advance, kerning, break rule).
    fn shape(&mut self, fonts: &FontLibrary, runs: &[TextRun<'_>], options: &LayoutOptions) {
        self.items.clear();
        self.runs.clear();
        let mut base = 0u32;
        let (mut before, mut prev_ch) = ('\n', '\n');
        // The previous glyph, for kerning: its face, id and size. Kerning
        // carries across runs that only differ in colour or decoration.
        let mut prev_glyph: Option<(FaceId, GlyphId, f32)> = None;
        for (run_index, run) in runs.iter().enumerate().take(usize::from(u16::MAX)) {
            let style = run.style;
            let size = if style.size.is_finite() {
                style.size.clamp(0.0, 4096.0)
            } else {
                0.0
            };
            let letter_spacing = sane_spacing(style.letter_spacing);
            let word_spacing = sane_spacing(style.word_spacing);
            let primary = fonts.face(style.face);
            let lm = primary.map(|f| f.line_metrics(size)).unwrap_or_default();
            let scale = primary.map_or(0.0, |f| f.scale(size));
            let space_advance = primary.map_or(0.0, |f| {
                f.glyph(' ').map_or(size * 0.25, |g| f.advance(g) * scale)
            });
            self.runs.push(RunInfo {
                style: TextStyle {
                    size,
                    letter_spacing,
                    word_spacing,
                    ..style
                },
                ascent: lm.ascent,
                descent: lm.descent,
                line_gap: lm.line_gap,
                space_advance,
                underline_offset: lm.underline_offset,
                underline_thickness: lm.underline_thickness,
                strikeout_offset: lm.strikeout_offset,
                strikeout_thickness: lm.strikeout_thickness,
            });
            let Some(primary) = primary else {
                base = base.saturating_add(run.text.len() as u32);
                continue;
            };
            let run_id = run_index as u16;
            let text = run.text;
            let mut chars = text.char_indices();
            while let Some((i, ch)) = chars.next() {
                let byte_start = base.saturating_add(i as u32);
                let mut item = Item {
                    face: style.face,
                    glyph: GlyphId(0),
                    advance: 0.0,
                    kern: 0.0,
                    byte_start,
                    byte_len: ch.len_utf8() as u32,
                    run: run_id,
                    chars: 1,
                    kind: GlyphKind::Glyph,
                    break_before: break_between(before, prev_ch, ch),
                    hyphen: 0.0,
                    // A mark that opens the text has nothing to ride on: it
                    // starts a character of its own, as `next_char` says.
                    mark: byte_start > 0 && crate::cursor::is_mark(ch),
                };
                before = prev_ch;
                prev_ch = ch;
                if is_line_feed(ch) {
                    // A carriage return and the line feed after it are one.
                    if ch == '\r' && text[i + 1..].starts_with('\n') {
                        chars.next();
                        item.byte_len = 2;
                        item.chars = 2;
                    }
                    prev_ch = '\n';
                    item.kind = GlyphKind::Newline;
                    item.break_before = false;
                    prev_glyph = None;
                } else if ch == '\t' {
                    item.kind = GlyphKind::Tab;
                    prev_glyph = None;
                } else if ch == '\u{00AD}' {
                    // A soft hyphen is nothing unless a line breaks at it.
                    item.kind = GlyphKind::ZeroWidth;
                    let (face_id, glyph) = fonts.resolve(style.face, '-');
                    if let Some(face) = fonts.face(face_id).filter(|_| glyph.0 != 0) {
                        item.face = face_id;
                        item.glyph = glyph;
                        item.hyphen = face.advance(glyph) * face.scale(size);
                    }
                } else if is_zero_width(ch) {
                    item.kind = GlyphKind::ZeroWidth;
                } else {
                    let (face_id, face, mut glyph): (FaceId, &Face, GlyphId) =
                        if let Some(g) = primary.glyph(ch) {
                            (style.face, primary, g)
                        } else {
                            let (id, g) = fonts.resolve(style.face, ch);
                            (id, fonts.face(id).unwrap_or(primary), g)
                        };
                    let s = if face_id == style.face {
                        scale
                    } else {
                        face.scale(size)
                    };
                    // Letters that are spaced apart are not tied together.
                    if options.ligatures && letter_spacing == 0.0 && face.starts_ligature(glyph) {
                        let mut buf = [glyph; 8];
                        let mut tail = [ch; 8];
                        let mut n = 1;
                        for c in text[i + ch.len_utf8()..].chars().take(7) {
                            let Some(g) = face.glyph(c) else { break };
                            buf[n] = g;
                            tail[n] = c;
                            n += 1;
                        }
                        if let Some((lig, used)) = face.ligature(&buf[..n]) {
                            glyph = lig;
                            for &c in &tail[1..used.min(n)] {
                                item.byte_len += c.len_utf8() as u32;
                                item.chars += 1;
                                chars.next();
                                // The break rule looks at the ligature's
                                // last letter, not its first.
                                before = prev_ch;
                                prev_ch = c;
                            }
                        }
                    }
                    item.face = face_id;
                    item.glyph = glyph;
                    item.advance = face.advance(glyph) * s + letter_spacing;
                    if is_break_space(ch) || is_glue(ch) && ch != '\u{2011}' {
                        item.kind = GlyphKind::Space;
                        item.advance += word_spacing;
                    }
                    if options.kerning
                        && let Some((pf, pg, ps)) = prev_glyph
                        && ps == size
                        && pf == face_id
                    {
                        item.kern = face.kerning(pg, glyph) * s;
                    }
                    prev_glyph = Some((face_id, glyph, size));
                }
                self.items.push(item);
            }
            base = base.saturating_add(text.len() as u32);
        }
        self.text_len = base;
    }

    /// Pass 2: items to lines and positioned glyphs.
    fn break_lines(&mut self, fonts: &FontLibrary, options: &LayoutOptions, max_lines: usize) {
        self.glyphs.clear();
        self.marks.clear();
        self.lines.clear();
        self.decorations.clear();
        self.decoration_lines.clear();
        self.truncated = false;
        self.split_word = false;
        let n = self.items.len();
        let max_width = if options.max_width.is_nan() {
            f32::INFINITY
        } else {
            options.max_width.max(0.0)
        };
        let wrap = if max_width.is_finite() {
            options.wrap
        } else {
            Wrap::None
        };
        let cut = match options.overflow {
            Overflow::Ellipsis => Cut::Ellipsis,
            Overflow::Clip => Cut::Clip,
            Overflow::Visible => Cut::None,
        };
        let tab_stops = options.tab_width.max(0.0);

        let mut start = 0usize;
        let mut i = 0usize;
        let mut x = 0.0f32;
        let mut last_break: Option<usize> = None;
        let mut done = false;
        while i < n && !done {
            let last_line = max_lines != 0 && self.lines.len() + 1 >= max_lines;
            let item = self.items[i];
            if item.kind == GlyphKind::Newline {
                if last_line && i + 1 < n {
                    // The last permitted line: what follows is left out.
                    // The line itself is cut only as the overflow rule says.
                    self.emit_line(fonts, start, i + 1, true, max_width, cut, true);
                    done = true;
                } else {
                    let over = wrap == Wrap::None && x > max_width + 0.01;
                    self.emit_line(
                        fonts,
                        start,
                        i + 1,
                        true,
                        max_width,
                        if over { cut } else { Cut::None },
                        false,
                    );
                }
                i += 1;
                start = i;
                x = 0.0;
                last_break = None;
                continue;
            }
            let mut advance = item.advance;
            if item.kind == GlyphKind::Tab {
                let stop = tab_stops * self.runs[usize::from(item.run)].space_advance;
                advance = if stop > 0.0 && stop.is_finite() {
                    ((x / stop).floor() + 1.0) * stop - x
                } else {
                    0.0
                };
                self.items[i].advance = advance;
            }
            // A break after a soft hyphen needs room for the hyphen it shows.
            let hyphen = if i > start {
                self.items[i - 1].hyphen
            } else {
                0.0
            };
            if i > start
                && (item.break_before || wrap == Wrap::Anywhere)
                && (hyphen == 0.0 || x + hyphen <= max_width + 0.01)
            {
                last_break = Some(i);
            }
            let kern = if i > start { item.kern } else { 0.0 };
            let next_x = x + kern + advance;
            let hangs = matches!(
                item.kind,
                GlyphKind::Space | GlyphKind::Tab | GlyphKind::ZeroWidth
            );
            if wrap != Wrap::None && !hangs && i > start && next_x > max_width + 0.01 {
                if last_line && cut != Cut::None {
                    // The last permitted line takes everything up to the
                    // next line feed and is cut to fit.
                    let end = (i..n)
                        .find(|&k| self.items[k].kind == GlyphKind::Newline)
                        .map_or(n, |k| k + 1);
                    self.emit_line(fonts, start, end, false, max_width, cut, true);
                    done = true;
                    break;
                }
                // No permitted break on this line: the word itself is split.
                self.split_word |= last_break.is_none() && wrap == Wrap::Word;
                let at = last_break.unwrap_or(i);
                // With nothing to cut, the last permitted line is wrapped
                // like any other and the text after it is left out.
                self.emit_line(fonts, start, at, false, max_width, Cut::None, last_line);
                if last_line {
                    done = true;
                    break;
                }
                start = at;
                i = at;
                x = 0.0;
                last_break = None;
                continue;
            }
            x = next_x;
            i += 1;
        }
        let full = max_lines != 0 && !self.lines.is_empty() && self.lines.len() >= max_lines;
        if !done && !full {
            let over = wrap == Wrap::None && x > max_width + 0.01;
            self.emit_line(
                fonts,
                start,
                n,
                false,
                max_width,
                if over { cut } else { Cut::None },
                false,
            );
        }
        self.place_lines(options, max_width);
    }

    /// Appends one line's glyphs with x relative to the line start.
    #[allow(clippy::too_many_arguments)]
    fn emit_line(
        &mut self,
        fonts: &FontLibrary,
        start: usize,
        end: usize,
        hard: bool,
        max_width: f32,
        cut: Cut,
        more_follows: bool,
    ) {
        let n = self.items.len();
        let line = self.lines.len() as u32;
        let first_glyph = self.glyphs.len();
        let byte_at =
            |items: &[Item], k: usize, len: u32| items.get(k).map_or(len, |it| it.byte_start);
        let byte_start = byte_at(&self.items, start, self.text_len);
        let mut byte_end = byte_at(&self.items, end, self.text_len);
        let mut x = 0.0f32;
        let mut cut_here = false;
        for k in start..end.min(n) {
            let mut item = self.items[k];
            if k > start {
                x += item.kern;
            }
            if item.hyphen > 0.0
                && k + 1 == end
                && end < n
                && !hard
                && x + item.hyphen <= max_width + 0.01
            {
                // The line breaks at this soft hyphen: show it.
                item.kind = GlyphKind::Glyph;
                item.advance = item.hyphen;
            }
            if item.mark {
                self.marks.push(self.glyphs.len() as u32);
            }
            let run = &self.runs[usize::from(item.run)];
            self.glyphs.push(PositionedGlyph {
                face: item.face,
                glyph: item.glyph,
                x,
                y: 0.0,
                advance: item.advance,
                size: run.style.size,
                color: run.style.color,
                byte_start: item.byte_start,
                byte_len: item.byte_len,
                line,
                run: item.run,
                chars: item.chars,
                kind: item.kind,
            });
            x += item.advance;
            if cut != Cut::None && x > max_width + 0.01 && item.kind == GlyphKind::Glyph {
                // Enough to know where to cut; the rest of the line is dropped.
                cut_here = true;
                break;
            }
        }
        if more_follows {
            // Text after this line is left out; its bytes count as this
            // line's, so that a caret past the cut has a place.
            self.truncated = true;
            byte_end = self.text_len;
        }
        if cut != Cut::None && (cut_here || more_follows) {
            self.truncated = true;
            let run_id = self.glyphs[first_glyph..]
                .last()
                .map_or_else(|| self.items.get(start).map_or(0, |it| it.run), |g| g.run);
            let ellipsis = if cut == Cut::Ellipsis {
                self.ellipsis(fonts, run_id)
            } else {
                None
            };
            // An ellipsis wider than the box itself is left out: the line
            // never grows past `max_width` to show one.
            let ellipsis = ellipsis
                .filter(|&(_, _, advance, count)| advance * f32::from(count) <= max_width + 0.01);
            let reserve = ellipsis.map_or(0.0, |(_, _, advance, count)| advance * f32::from(count));
            // Drop glyphs from the end until the line, plus the ellipsis, fits.
            while self.glyphs.len() > first_glyph {
                let Some(g) = self.glyphs.last().copied() else {
                    break;
                };
                let fits = g.x + g.advance + reserve <= max_width + 0.01;
                let keeps = g.kind == GlyphKind::Glyph
                    || (cut == Cut::Clip && g.kind != GlyphKind::Newline);
                if fits && keeps {
                    break;
                }
                self.glyphs.pop();
                if self.marks.last() == Some(&(self.glyphs.len() as u32)) {
                    self.marks.pop();
                }
            }
            let mut pen = self.glyphs[first_glyph..]
                .last()
                .map_or(0.0, |g| g.x + g.advance);
            let cut_byte = self.glyphs[first_glyph..]
                .last()
                .map_or(byte_start, |g| g.byte_start + g.byte_len);
            if let Some((face, glyph, advance, count)) = ellipsis {
                let run = &self.runs[usize::from(run_id)];
                for _ in 0..count {
                    self.glyphs.push(PositionedGlyph {
                        face,
                        glyph,
                        x: pen,
                        y: 0.0,
                        advance,
                        size: run.style.size,
                        color: run.style.color,
                        byte_start: cut_byte,
                        byte_len: 0,
                        line,
                        run: run_id,
                        chars: 0,
                        kind: GlyphKind::Ellipsis,
                    });
                    pen += advance;
                }
            }
            // The line feed keeps its place after the cut so that the caret
            // can still sit at the end of this line.
            let feed = end.checked_sub(1).and_then(|k| self.items.get(k)).copied();
            if let Some(it) =
                feed.filter(|it| !more_follows && end > start && it.kind == GlyphKind::Newline)
            {
                let run = &self.runs[usize::from(it.run)];
                self.glyphs.push(PositionedGlyph {
                    face: it.face,
                    glyph: it.glyph,
                    x: pen,
                    y: 0.0,
                    advance: 0.0,
                    size: run.style.size,
                    color: run.style.color,
                    byte_start: it.byte_start,
                    byte_len: it.byte_len,
                    line,
                    run: it.run,
                    chars: it.chars,
                    kind: GlyphKind::Newline,
                });
            }
        }

        // Metrics: the tallest run on the line; an empty line takes the
        // metrics of the run in force where it starts.
        let (mut ascent, mut descent, mut gap) = (0.0f32, 0.0f32, 0.0f32);
        let mut width = 0.0f32;
        let mut seen: Option<u16> = None;
        for g in &self.glyphs[first_glyph..] {
            if matches!(g.kind, GlyphKind::Glyph | GlyphKind::Ellipsis) {
                // Spacing after the last letter is not part of the line.
                width = g.x + g.advance - self.runs[usize::from(g.run)].style.letter_spacing;
            }
            if seen != Some(g.run) {
                seen = Some(g.run);
                let r = &self.runs[usize::from(g.run)];
                ascent = ascent.max(r.ascent);
                descent = descent.max(r.descent);
                gap = gap.max(r.line_gap);
            }
        }
        if seen.is_none() {
            let run = self
                .items
                .get(start.min(n.saturating_sub(1)))
                .map_or(self.runs.len().saturating_sub(1), |it| usize::from(it.run));
            if let Some(r) = self.runs.get(run) {
                ascent = r.ascent;
                descent = r.descent;
                gap = r.line_gap;
            }
        }
        self.lines.push(Line {
            glyphs: first_glyph as u32..self.glyphs.len() as u32,
            bytes: byte_start..byte_end.max(byte_start),
            x: 0.0,
            baseline: 0.0,
            top: 0.0,
            // Carries the line gap until `place_lines` turns it into a height.
            height: gap,
            width,
            ascent,
            descent,
            hard_break: hard,
        });
    }

    /// The glyph(s) that stand for cut text in the style of run `run_id`:
    /// face, glyph, advance of each, and how many (one "…" or three ".").
    fn ellipsis(&self, fonts: &FontLibrary, run_id: u16) -> Option<(FaceId, GlyphId, f32, u8)> {
        let run = self.runs.get(usize::from(run_id))?;
        let style = run.style;
        let (face, glyph, count) = match fonts.resolve(style.face, '\u{2026}') {
            (_, GlyphId(0)) => {
                let (face, glyph) = fonts.resolve(style.face, '.');
                (face, glyph, 3)
            }
            (face, glyph) => (face, glyph, 1),
        };
        let f = fonts.face(face)?;
        Some((
            face,
            glyph,
            f.advance(glyph) * f.scale(style.size) + style.letter_spacing,
            count,
        ))
    }

    /// Pass 3: vertical positions, alignment, justification, decorations.
    fn place_lines(&mut self, options: &LayoutOptions, max_width: f32) {
        let spacing = if options.line_spacing.is_finite() {
            options.line_spacing.clamp(0.0, 1.0e4)
        } else {
            1.0
        };
        let snap = options.snap_to_pixels;
        let widest = self.lines.iter().fold(0.0f32, |w, l| w.max(l.width));
        let box_width = if max_width.is_finite() {
            max_width
        } else {
            widest
        };
        let mut y = 0.0f32;
        let count = self.lines.len();
        for (index, line) in self.lines.iter_mut().enumerate() {
            let content = line.ascent + line.descent;
            let height = (content + line.height) * spacing;
            line.top = y;
            line.height = height;
            line.baseline = y + (height - content) * 0.5 + line.ascent;
            y += height;
            if line.hard_break && index + 1 < count {
                y += sane_spacing(options.paragraph_spacing);
            }
        }
        self.width = widest;
        self.height = y;
        let shift_y = if options.max_height.is_finite() {
            match options.vertical_align {
                VerticalAlign::Top => 0.0,
                VerticalAlign::Middle => (options.max_height - y) * 0.5,
                VerticalAlign::Bottom => options.max_height - y,
            }
        } else {
            0.0
        };
        for (index, line) in self.lines.iter_mut().enumerate() {
            line.top += shift_y;
            line.baseline += shift_y;
            let slack = box_width - line.width;
            line.x = match options.align {
                Align::Left | Align::Justify => 0.0,
                Align::Center => slack * 0.5,
                Align::Right => slack,
            };
            if snap {
                line.baseline = line.baseline.round();
                line.x = line.x.round();
            }
            let glyphs = &mut self.glyphs[line.glyphs.start as usize..line.glyphs.end as usize];
            let mut stretch = 0.0;
            if options.align == Align::Justify
                && !line.hard_break
                && index + 1 < count
                && slack > 0.0
            {
                // Widen the spaces between the first and last visible glyph.
                let last = glyphs
                    .iter()
                    .rposition(|g| g.kind == GlyphKind::Glyph)
                    .unwrap_or(0);
                let spaces = glyphs[..last]
                    .iter()
                    .filter(|g| g.kind == GlyphKind::Space)
                    .count();
                if spaces > 0 {
                    stretch = slack / spaces as f32;
                    line.width = box_width;
                }
            }
            let mut shift = line.x;
            for g in glyphs {
                g.x += shift;
                g.y = line.baseline;
                if stretch > 0.0 && g.kind == GlyphKind::Space {
                    g.advance += stretch;
                    shift += stretch;
                }
            }
        }
        if options.align == Align::Justify {
            self.width = self.lines.iter().fold(0.0f32, |w, l| w.max(l.width));
        }
        self.decorate(snap);
    }

    /// Builds underline and strikethrough bars from the placed glyphs.
    fn decorate(&mut self, snap: bool) {
        for (line_index, line) in self.lines.iter().enumerate() {
            let glyphs = &self.glyphs[line.glyphs.start as usize..line.glyphs.end as usize];
            let visible = glyphs
                .iter()
                .rposition(|g| matches!(g.kind, GlyphKind::Glyph | GlyphKind::Ellipsis))
                .map_or(0, |k| k + 1);
            let glyphs = &glyphs[..visible];
            let mut i = 0;
            while i < glyphs.len() {
                let run_id = glyphs[i].run;
                let mut j = i + 1;
                while j < glyphs.len() && glyphs[j].run == run_id {
                    j += 1;
                }
                let run = &self.runs[usize::from(run_id)];
                let x = glyphs[i].x;
                // A bar stops at the last letter, not after its letter spacing.
                let tail = if j == glyphs.len() {
                    run.style.letter_spacing
                } else {
                    0.0
                };
                let width = glyphs[j - 1].x + glyphs[j - 1].advance - tail - x;
                let mut bar = |centre: f32, thickness: f32| {
                    let (mut y, mut height) = (centre - thickness * 0.5, thickness.max(0.5));
                    if snap {
                        height = height.round().max(1.0);
                        y = (centre - height * 0.5).round();
                    }
                    self.decorations.push(Decoration {
                        x,
                        y,
                        width,
                        height,
                        color: run.style.color,
                    });
                    self.decoration_lines.push(line_index as u32);
                };
                if run.style.underline && width > 0.0 {
                    bar(
                        line.baseline + run.underline_offset,
                        run.underline_thickness,
                    );
                }
                if run.style.strikethrough && width > 0.0 {
                    bar(
                        line.baseline - run.strikeout_offset,
                        run.strikeout_thickness,
                    );
                }
                i = j;
            }
        }
    }

    /// Appends the layout's quads to `out`, moved by (`origin_x`, `origin_y`):
    /// one per visible glyph, then one per decoration bar (sampling the
    /// atlas's white block). Glyphs missing from the atlas are rasterised
    /// into it now.
    ///
    /// Coverage atlases place glyphs on whole pixels with a cached
    /// sub-pixel shift; distance-field atlases place them exactly.
    pub fn build_quads(
        &self,
        fonts: &FontLibrary,
        atlas: &mut GlyphAtlas,
        origin_x: f32,
        origin_y: f32,
        out: &mut Vec<GlyphQuad>,
    ) {
        self.build_quads_range(fonts, atlas, origin_x, origin_y, 0..usize::MAX, out);
    }

    /// As [`TextLayout::build_quads`], for the part of the text inside the
    /// byte range `bytes` only: glyphs that start in the range, and the
    /// stretch of each decoration bar under them. The layout itself does
    /// not change, so text can be revealed a character at a time without
    /// anything moving. An origin that is not finite produces no quads.
    pub fn build_quads_range(
        &self,
        fonts: &FontLibrary,
        atlas: &mut GlyphAtlas,
        origin_x: f32,
        origin_y: f32,
        bytes: Range<usize>,
        out: &mut Vec<GlyphQuad>,
    ) {
        if !(origin_x.is_finite() && origin_y.is_finite()) {
            return;
        }
        let all = bytes.start == 0 && bytes.end >= self.text_len as usize;
        let inside = |g: &PositionedGlyph| {
            all || (g.byte_start as usize >= bytes.start && (g.byte_start as usize) < bytes.end)
        };
        let base = out.len();
        let coverage = matches!(atlas.mode(), AtlasMode::Coverage);
        // Growing the atlas mid-way changes the UV scale: start over (the
        // glyphs are cached by then, so the second pass does not grow).
        for _ in 0..8 {
            out.truncate(base);
            let size_generation = atlas.size_generation();
            for g in &self.glyphs {
                if !matches!(g.kind, GlyphKind::Glyph | GlyphKind::Ellipsis) || !inside(g) {
                    continue;
                }
                let (px, py) = (origin_x + g.x, origin_y + g.y);
                let key = GlyphKey {
                    face: g.face,
                    glyph: g.glyph,
                    size: g.size,
                    subpixel_x: px,
                };
                let Some(a) = atlas.glyph(fonts, key) else {
                    continue;
                };
                let (x0, y0) = if coverage {
                    (px.floor() + a.left, py.round() - a.top)
                } else {
                    (px + a.left, py - a.top)
                };
                let (iw, ih) = (1.0 / atlas.width() as f32, 1.0 / atlas.height() as f32);
                out.push(GlyphQuad {
                    x0,
                    y0,
                    x1: x0 + a.width,
                    y1: y0 + a.height,
                    u0: a.rect.x as f32 * iw,
                    v0: a.rect.y as f32 * ih,
                    u1: (a.rect.x + a.rect.width) as f32 * iw,
                    v1: (a.rect.y + a.rect.height) as f32 * ih,
                    color: g.color,
                    distance_range: a.distance_range,
                });
            }
            if atlas.size_generation() == size_generation {
                break;
            }
        }
        let [u, v] = atlas.white_uv();
        // A bar samples the opaque block. In a distance-field atlas it is
        // given the field's full range, which the field formula turns into
        // full opacity; in a coverage atlas the texel is the opacity.
        let bar_range = match atlas.mode() {
            AtlasMode::Coverage => 0.0,
            AtlasMode::Sdf { spread, .. } => 2.0 * spread,
        };
        for (d, &line) in self.decorations.iter().zip(&self.decoration_lines) {
            let (mut x0, mut x1) = (d.x, d.x + d.width);
            if !all {
                // Keep the part of the bar under the glyphs that are shown.
                let Some(line) = self.lines.get(line as usize) else {
                    continue;
                };
                let shown = self.line_glyphs(line).iter().filter(|g| inside(g));
                let (lo, hi) = shown.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), g| {
                    (lo.min(g.x), hi.max(g.x + g.advance))
                });
                x0 = x0.max(lo);
                x1 = x1.min(hi);
            }
            if x1 > x0 {
                out.push(GlyphQuad {
                    x0: origin_x + x0,
                    y0: origin_y + d.y,
                    x1: origin_x + x1,
                    y1: origin_y + d.y + d.height,
                    u0: u,
                    v0: v,
                    u1: u,
                    v1: v,
                    color: d.color,
                    distance_range: bar_range,
                });
            }
        }
    }

    /// Lays out `text` at the largest size from `style.size` down to
    /// `min_size` at which it fits the options' box — no line wider than
    /// `max_width`, no word split in the middle, all lines inside
    /// `max_height` and `max_lines` — and returns that size. When even `min_size` does not fit, the layout is at
    /// `min_size` with the options' overflow rule applied.
    ///
    /// Costs up to nine layouts; do it when the text or the box changes, not
    /// every frame.
    pub fn layout_fit(
        &mut self,
        fonts: &FontLibrary,
        text: &str,
        style: &TextStyle,
        options: &LayoutOptions,
        min_size: f32,
    ) -> f32 {
        let max_size = finite_or_zero(style.size).max(0.0);
        let min_size = finite_or_zero(min_size).clamp(0.0, max_size);
        let probe = LayoutOptions {
            overflow: Overflow::Visible,
            max_lines: 0,
            ..*options
        };
        let fits = |layout: &mut Self, size: f32| {
            layout.layout(fonts, text, &TextStyle { size, ..*style }, &probe);
            let lines_ok = options.max_lines == 0 || layout.lines.len() <= options.max_lines;
            lines_ok
                && !layout.split_word
                && layout.width <= options.max_width + 0.01
                && layout.height <= options.max_height + 0.01
        };
        let mut best = min_size;
        if fits(self, max_size) {
            best = max_size;
        } else if fits(self, min_size) {
            let (mut lo, mut hi) = (min_size, max_size);
            for _ in 0..7 {
                let mid = f32::midpoint(lo, hi);
                if fits(self, mid) { lo = mid } else { hi = mid }
            }
            best = lo;
        }
        self.layout(
            fonts,
            text,
            &TextStyle {
                size: best,
                ..*style
            },
            options,
        );
        best
    }

    /// The line a caret position is on.
    fn line_of(&self, at: CaretPosition) -> usize {
        let index = at.index.min(self.text_len as usize) as u32;
        let li = self
            .lines
            .partition_point(|l| l.bytes.start <= index)
            .saturating_sub(1);
        // The end of a wrapped line and the start of the next share an
        // index; the affinity says which of the two is meant.
        let wrapped_here = li > 0
            && self.lines.get(li).is_some_and(|l| l.bytes.start == index)
            && self.lines.get(li - 1).is_some_and(|l| !l.hard_break);
        if at.affinity == Affinity::Upstream && wrapped_here {
            li - 1
        } else {
            li
        }
    }

    fn line_index_of(&self, byte_index: usize) -> usize {
        self.line_of(byte_index.into())
    }

    fn line_glyphs(&self, line: &Line) -> &[PositionedGlyph] {
        self.glyphs
            .get(line.glyphs.start as usize..line.glyphs.end as usize)
            .unwrap_or(&[])
    }

    /// Where the caret sits when it is before byte `byte_index` of the text.
    ///
    /// An index at a wrap point is taken as the start of the following
    /// line; use [`TextLayout::caret_at`] with [`Affinity::Upstream`] for
    /// the end of the line before it. An index past the text is its end.
    #[must_use]
    pub fn caret(&self, byte_index: usize) -> Caret {
        self.caret_at(byte_index)
    }

    /// Where the caret sits at a position: a byte index, or an index with
    /// an affinity as [`TextLayout::hit_test`], [`TextLayout::line_end`],
    /// [`TextLayout::caret_up`] and [`TextLayout::caret_down`] return it.
    #[must_use]
    pub fn caret_at(&self, at: impl Into<CaretPosition>) -> Caret {
        let at = at.into();
        let li = self.line_of(at);
        let Some(line) = self.lines.get(li) else {
            return Caret::default();
        };
        let index = at.index.min(self.text_len as usize) as u32;
        let glyphs = self.line_glyphs(line);
        let k = glyphs.partition_point(|g| {
            g.byte_start.saturating_add(g.byte_len) <= index && g.kind != GlyphKind::Newline
        });
        let x = match glyphs.get(k) {
            Some(g) if index <= g.byte_start || g.byte_len == 0 => g.x,
            Some(g) => g.x + g.advance * (index - g.byte_start) as f32 / g.byte_len as f32,
            None => glyphs.last().map_or(line.x, |g| g.x + g.advance),
        };
        Caret {
            x,
            top: line.baseline - line.ascent,
            height: line.ascent + line.descent,
            line: li as u32,
        }
    }

    /// The caret position nearest to a point in layout pixels.
    ///
    /// The index is always a place a caret may stop: never between a
    /// letter and a mark that rides on it. Right of a wrapped line the
    /// answer has [`Affinity::Upstream`], so that the caret is drawn at the
    /// end of that line and not at the start of the next.
    #[must_use]
    pub fn hit_test(&self, x: f32, y: f32) -> CaretPosition {
        let li = self
            .lines
            .iter()
            .position(|l| y < l.top + l.height)
            .unwrap_or(self.lines.len().saturating_sub(1));
        self.hit_line(li, x)
    }

    fn hit_line(&self, li: usize, x: f32) -> CaretPosition {
        let Some(line) = self.lines.get(li) else {
            return CaretPosition::default();
        };
        for (offset, g) in self.line_glyphs(line).iter().enumerate() {
            if matches!(g.kind, GlyphKind::Newline | GlyphKind::Ellipsis)
                || self
                    .marks
                    .binary_search(&(line.glyphs.start + offset as u32))
                    .is_ok()
            {
                continue;
            }
            // A ligature of single-byte characters has a caret stop inside
            // it for each character.
            let parts = if g.chars > 1 && u32::from(g.chars) == g.byte_len {
                u32::from(g.chars)
            } else {
                1
            };
            for part in 0..parts {
                if x < g.x + g.advance * (part as f32 + 0.5) / parts as f32 {
                    return ((g.byte_start + part * g.byte_len / parts) as usize).into();
                }
            }
        }
        self.line_end_of(li)
    }

    /// The caret position at the visual end of a line: before its line
    /// feed, before the first of the spaces that a wrap left hanging (they
    /// may reach past the box; the text does not), or — when the line was
    /// wrapped with nothing to hang — its last index with upstream
    /// affinity.
    fn line_end_of(&self, li: usize) -> CaretPosition {
        let Some(line) = self.lines.get(li) else {
            return CaretPosition::default();
        };
        let wrapped = !line.hard_break && li + 1 < self.lines.len();
        let glyphs = self.line_glyphs(line);
        match glyphs.last() {
            Some(g) if g.kind == GlyphKind::Newline => (g.byte_start as usize).into(),
            Some(g) if g.kind == GlyphKind::Space && wrapped => {
                let text = glyphs
                    .iter()
                    .rposition(|g| g.kind != GlyphKind::Space)
                    .map_or(0, |k| k + 1);
                (glyphs
                    .get(text)
                    .map_or(g.byte_start, |first| first.byte_start) as usize)
                    .into()
            }
            _ => CaretPosition {
                index: line.bytes.end as usize,
                affinity: if wrapped {
                    Affinity::Upstream
                } else {
                    Affinity::Downstream
                },
            },
        }
    }

    /// The caret position at the start of the line holding `at`.
    #[must_use]
    pub fn line_start(&self, at: impl Into<CaretPosition>) -> CaretPosition {
        self.lines
            .get(self.line_of(at.into()))
            .map_or(0, |l| l.bytes.start as usize)
            .into()
    }

    /// The caret position at the end of the line holding `at`. Asking again
    /// from the answer stays on the same line.
    #[must_use]
    pub fn line_end(&self, at: impl Into<CaretPosition>) -> CaretPosition {
        self.line_end_of(self.line_of(at.into()))
    }

    /// The caret position one line up from `at`, keeping horizontal
    /// position `preferred_x` (pass the x the caret had when vertical
    /// movement started, or `None` to use its current x). On the first line
    /// the answer is the start of the text.
    #[must_use]
    pub fn caret_up(
        &self,
        at: impl Into<CaretPosition>,
        preferred_x: Option<f32>,
    ) -> CaretPosition {
        let at = at.into();
        let li = self.line_of(at);
        if li == 0 {
            return CaretPosition::default();
        }
        self.hit_line(li - 1, preferred_x.unwrap_or_else(|| self.caret_at(at).x))
    }

    /// The caret position one line down from `at`; on the last line the
    /// answer is the end of the text. See [`TextLayout::caret_up`].
    #[must_use]
    pub fn caret_down(
        &self,
        at: impl Into<CaretPosition>,
        preferred_x: Option<f32>,
    ) -> CaretPosition {
        let at = at.into();
        let li = self.line_of(at);
        if li + 1 >= self.lines.len() {
            return (self.text_len as usize).into();
        }
        self.hit_line(li + 1, preferred_x.unwrap_or_else(|| self.caret_at(at).x))
    }

    /// Appends one rectangle per line covering the bytes in `range`, for
    /// drawing a selection. The rectangles' colour is transparent black:
    /// set your own.
    pub fn selection_rects(&self, range: Range<usize>, out: &mut Vec<Decoration>) {
        let (from, to) = (
            range.start.min(range.end),
            range.end.max(range.start).min(self.text_len as usize),
        );
        if from >= to {
            return;
        }
        for li in self.line_index_of(from)..=self.line_index_of(to) {
            let Some(line) = self.lines.get(li) else {
                break;
            };
            let (ls, le) = (line.bytes.start as usize, line.bytes.end as usize);
            if to <= ls || from >= le {
                continue;
            }
            let glyphs = self.line_glyphs(line);
            let x0 = if from <= ls {
                glyphs.first().map_or(line.x, |g| g.x)
            } else {
                self.caret(from).x
            };
            let x1 = if to >= le {
                // A selected line feed shows as a small nub past the text.
                let nub = if line.hard_break {
                    (line.ascent + line.descent) * 0.25
                } else {
                    0.0
                };
                glyphs.last().map_or(line.x, |g| g.x + g.advance) + nub
            } else {
                self.caret(to).x
            };
            if x1 > x0 {
                out.push(Decoration {
                    x: x0,
                    y: line.baseline - line.ascent,
                    width: x1 - x0,
                    height: line.ascent + line.descent,
                    color: [0.0; 4],
                });
            }
        }
    }
}

/// Measures text without keeping the layout: `[width, height]` in pixels.
///
/// Allocates; in a hot path keep a [`TextLayout`] and read its
/// [`TextLayout::width`] and [`TextLayout::height`] instead.
#[must_use]
pub fn measure(
    fonts: &FontLibrary,
    text: &str,
    style: &TextStyle,
    options: &LayoutOptions,
) -> [f32; 2] {
    let mut layout = TextLayout::new();
    layout.layout(fonts, text, style, options);
    [layout.width(), layout.height()]
}
