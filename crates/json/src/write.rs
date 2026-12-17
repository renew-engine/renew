//! Writing JSON: a streaming writer, and the two pieces of it that have
//! rules worth getting right once — string escaping and number spelling.
//!
//! [`Writer`] appends to a `String` the caller owns. It keeps its
//! nesting in a fixed array, so writing a token allocates only when the
//! output itself has to grow, and it refuses to nest deeper than the
//! reader beside it will read: every document it finishes parses with
//! [`Json::parse`](crate::Json::parse).
//!
//! # Numbers
//!
//! Integers are written digit for digit. A float is written with the
//! fewest digits that read back to the same bits, as plain decimal when
//! its exponent is small (`0.001`, `1250000.0`) and with an exponent
//! otherwise (`1e300`, `2.5e-9`). A float with no fraction keeps a `.0`
//! so that it still reads as a float. NaN and the infinities have no
//! JSON spelling and are refused.

use crate::text::Str;
use crate::{Kind, MAX_DEPTH, MAX_NUMBER_LEN, Value};
use core::fmt::{self, Write as _};

/// Why the writer refused a call.
///
/// Every variant is a mistake in the order of calls or in a value handed
/// over, never a property of the output: the writer cannot run out of
/// anything but memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteError {
    /// [`Writer::key`] was called outside an object.
    KeyOutsideObject,
    /// A value was written inside an object without a key before it.
    ValueWithoutKey,
    /// A key was written and then another key, or the end of the object,
    /// followed with no value in between.
    KeyWithoutValue,
    /// `end_object` closed an array, `end_array` closed an object, or
    /// either was called with nothing open.
    MismatchedEnd,
    /// Containers were nested deeper than the reader will follow.
    TooDeep {
        /// The deepest nesting allowed.
        limit: usize,
    },
    /// A float was NaN or infinite, which JSON cannot spell.
    NumberNotFinite,
    /// Text handed to [`Writer::raw_number`] is not a JSON number.
    InvalidNumber,
    /// [`Writer::finish`] was called with a container still open or no
    /// value written at all.
    Incomplete,
    /// A second top-level value was written; a document is one value.
    RootAlreadyWritten,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyOutsideObject => f.write_str("a key was written outside an object"),
            Self::ValueWithoutKey => f.write_str("a value was written in an object without a key"),
            Self::KeyWithoutValue => f.write_str("a key was written and given no value"),
            Self::MismatchedEnd => f.write_str("a container was closed that was not open"),
            Self::TooDeep { limit } => write!(f, "containers are nested deeper than {limit}"),
            Self::NumberNotFinite => f.write_str("a number is NaN or infinite"),
            Self::InvalidNumber => f.write_str("the text is not a JSON number"),
            Self::Incomplete => f.write_str("the document is not complete"),
            Self::RootAlreadyWritten => f.write_str("the document already has its one value"),
        }
    }
}

impl core::error::Error for WriteError {}

/// How nested values are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Indent {
    /// No whitespace at all.
    #[default]
    Compact,
    /// One member per line, indented by this many spaces per level.
    Spaces(u8),
    /// One member per line, indented by one tab per level.
    Tab,
}

/// How a document is spelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteOptions {
    /// Layout of nested values.
    pub indent: Indent,
    /// Write every character above U+007F as a `\uXXXX` escape, for
    /// channels that are not clean for UTF-8.
    pub ascii_only: bool,
    /// End the finished document with a line feed, as text files do.
    pub trailing_newline: bool,
}

impl WriteOptions {
    /// No whitespace, UTF-8 as it is.
    pub const COMPACT: Self = Self {
        indent: Indent::Compact,
        ascii_only: false,
        trailing_newline: false,
    };

    /// Two-space indentation and a final line feed: a file a person will
    /// open and a version-control system will diff.
    pub const PRETTY: Self = Self {
        indent: Indent::Spaces(2),
        ascii_only: false,
        trailing_newline: true,
    };
}

/// A fixed-size text buffer, for formatting a number without allocating.
struct Scratch {
    bytes: [u8; Self::LEN],
    len: usize,
}

impl Scratch {
    /// Longer than any `f64` in exponent form (24 characters).
    const LEN: usize = 40;

    const fn new() -> Self {
        Self {
            bytes: [0; Self::LEN],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }
}

impl fmt::Write for Scratch {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        let room = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        room.copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Lay out a float from its shortest exponent form.
///
/// `exponent_form` is what the standard library's `{:e}` produced:
/// an optional sign, digits with an optional point after the first, `e`,
/// and a decimal exponent. Those digits are already the fewest that
/// round-trip; all that is decided here is where the point goes.
fn layout_float(out: &mut String, exponent_form: &str) -> Result<(), WriteError> {
    let (negative, unsigned) = match exponent_form.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, exponent_form),
    };
    let (mantissa, exponent) = unsigned
        .split_once('e')
        .ok_or(WriteError::NumberNotFinite)?;
    let exponent: i32 = exponent.parse().map_err(|_| WriteError::NumberNotFinite)?;
    let (head, tail) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if !mantissa
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return Err(WriteError::NumberNotFinite);
    }
    if negative {
        out.push('-');
    }
    if head == "0" && tail.is_empty() {
        out.push_str("0.0");
        return Ok(());
    }
    // The value is `head.tail × 10^exponent`. Counting digits, the
    // decimal point sits `point` digits into `head ++ tail`.
    let digits = head.len() + tail.len();
    let point = exponent.saturating_add(1);
    let zeros = |out: &mut String, count: usize| out.extend(core::iter::repeat_n('0', count));
    match usize::try_from(point) {
        // 1 ≤ point ≤ 21: a number written out in full.
        Ok(point @ 1..=21) => {
            if digits <= point {
                out.push_str(head);
                out.push_str(tail);
                zeros(out, point - digits);
                out.push_str(".0");
            } else {
                // `head` is one digit, so the split falls inside `tail`.
                let (whole, fraction) = tail
                    .split_at_checked(point - head.len())
                    .unwrap_or((tail, ""));
                out.push_str(head);
                out.push_str(whole);
                out.push('.');
                out.push_str(fraction);
            }
        }
        // -6 < point ≤ 0: a small fraction written out in full.
        _ if point > -6 && point <= 0 => {
            out.push_str("0.");
            zeros(out, usize::try_from(point.unsigned_abs()).unwrap_or(0));
            out.push_str(head);
            out.push_str(tail);
        }
        _ => {
            out.push_str(head);
            if !tail.is_empty() {
                out.push('.');
                out.push_str(tail);
            }
            out.push('e');
            // Writing an integer into a `String` cannot fail.
            let _ = write!(out, "{exponent}");
        }
    }
    Ok(())
}

fn write_exponent_form(out: &mut String, value: impl fmt::LowerExp) -> Result<(), WriteError> {
    let mut scratch = Scratch::new();
    write!(scratch, "{value:e}").map_err(|_| WriteError::NumberNotFinite)?;
    layout_float(out, scratch.as_str())
}

/// Append `value` to `out` as the shortest JSON number that reads back
/// to the same bits.
///
/// # Errors
///
/// [`WriteError::NumberNotFinite`] for NaN and the infinities; nothing
/// is written.
pub fn write_f64(out: &mut String, value: f64) -> Result<(), WriteError> {
    if !value.is_finite() {
        return Err(WriteError::NumberNotFinite);
    }
    write_exponent_form(out, value)
}

/// Append `value` to `out` as the shortest JSON number that reads back
/// to the same `f32`.
///
/// Shorter than widening to `f64` first would give: `0.1_f32` is written
/// `0.1`, not `0.10000000149011612`.
///
/// # Errors
///
/// [`WriteError::NumberNotFinite`] for NaN and the infinities; nothing
/// is written.
pub fn write_f32(out: &mut String, value: f32) -> Result<(), WriteError> {
    if !value.is_finite() {
        return Err(WriteError::NumberNotFinite);
    }
    write_exponent_form(out, value)
}

/// Is `text` a number by JSON's grammar, and short enough to read back?
#[must_use]
pub fn is_number(text: &str) -> bool {
    if text.len() > MAX_NUMBER_LEN {
        return false;
    }
    let digits = |bytes: &[u8]| {
        bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut rest = text.as_bytes();
    rest = rest.strip_prefix(b"-").unwrap_or(rest);
    let whole = digits(rest);
    if whole == 0 || (whole > 1 && rest.first() == Some(&b'0')) {
        return false;
    }
    rest = rest.get(whole..).unwrap_or(&[]);
    if let Some(after_point) = rest.strip_prefix(b".") {
        let fraction = digits(after_point);
        if fraction == 0 {
            return false;
        }
        rest = after_point.get(fraction..).unwrap_or(&[]);
    }
    if let Some(after_e) = rest.strip_prefix(b"e").or_else(|| rest.strip_prefix(b"E")) {
        let after_sign = after_e
            .strip_prefix(b"+")
            .or_else(|| after_e.strip_prefix(b"-"))
            .unwrap_or(after_e);
        let exponent = digits(after_sign);
        if exponent == 0 {
            return false;
        }
        rest = after_sign.get(exponent..).unwrap_or(&[]);
    }
    rest.is_empty()
}

fn push_unicode_escape(out: &mut String, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push_str("\\u");
    for shift in [12_u16, 8, 4, 0] {
        let nibble = usize::from((unit >> shift) & 0xF);
        out.push(char::from(HEX.get(nibble).copied().unwrap_or(b'0')));
    }
}

/// The escape `character` needs inside a JSON string, written to `out`;
/// `false` if it needs none and nothing was written.
fn push_escaped(out: &mut String, character: char, ascii_only: bool) -> bool {
    match character {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{8}' => out.push_str("\\b"),
        '\u{c}' => out.push_str("\\f"),
        // Control characters must be escaped; the two line separators
        // are legal raw and break every consumer that treats the text as
        // script source, so they are escaped as well.
        '\u{0}'..='\u{1f}' | '\u{7f}' | '\u{2028}' | '\u{2029}' => {
            push_unicode_escape(out, u16::try_from(u32::from(character)).unwrap_or(0xFFFD));
        }
        other if ascii_only && !other.is_ascii() => {
            let mut units = [0_u16; 2];
            for unit in other.encode_utf16(&mut units) {
                push_unicode_escape(out, *unit);
            }
        }
        _ => return false,
    }
    true
}

/// Append `text` to `out` as a JSON string: quoted, with everything
/// that must be escaped escaped. With `ascii_only`, every character
/// above U+007F becomes a `\uXXXX` escape (a surrogate pair where one is
/// needed).
pub fn write_str(out: &mut String, text: &str, ascii_only: bool) {
    out.push('"');
    // Runs that need no escape are copied whole.
    let mut run_start = 0;
    for (at, character) in text.char_indices() {
        let plain = match character {
            '"' | '\\' | '\u{0}'..='\u{1f}' | '\u{7f}' | '\u{2028}' | '\u{2029}' => false,
            other => !ascii_only || other.is_ascii(),
        };
        if plain {
            continue;
        }
        out.push_str(text.get(run_start..at).unwrap_or(""));
        push_escaped(out, character, ascii_only);
        run_start = at + character.len_utf8();
    }
    out.push_str(text.get(run_start..).unwrap_or(""));
    out.push('"');
}

/// Append a string the reader parsed, re-escaped, without decoding it
/// into a buffer first.
fn write_parsed_str(out: &mut String, text: Str<'_>, ascii_only: bool) {
    if let Some(plain) = text.as_plain() {
        write_str(out, plain, ascii_only);
        return;
    }
    out.push('"');
    for character in text.chars() {
        if !push_escaped(out, character, ascii_only) {
            out.push(character);
        }
    }
    out.push('"');
}

/// What the innermost open container is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// An array with nothing in it yet.
    ArrayEmpty,
    /// An array with at least one element.
    ArrayFilled,
    /// An object with nothing in it yet.
    ObjectEmpty,
    /// An object whose last key has no value yet.
    ObjectKey,
    /// An object with at least one complete member.
    ObjectFilled,
}

/// A streaming JSON writer.
///
/// ```
/// use renew_json::write::Writer;
///
/// let mut text = String::new();
/// let mut writer = Writer::compact(&mut text);
/// writer.begin_object()?;
/// writer.key("name")?;
/// writer.str("hull")?;
/// writer.key("scale")?;
/// writer.begin_array()?;
/// writer.u64(1)?;
/// writer.f64(2.5)?;
/// writer.end_array()?;
/// writer.end_object()?;
/// writer.finish()?;
/// assert_eq!(text, r#"{"name":"hull","scale":[1,2.5]}"#);
/// # Ok::<(), renew_json::write::WriteError>(())
/// ```
#[derive(Debug)]
pub struct Writer<'o> {
    out: &'o mut String,
    options: WriteOptions,
    stack: [Frame; MAX_DEPTH],
    depth: usize,
    root_written: bool,
}

impl<'o> Writer<'o> {
    /// A writer appending to `out`.
    pub fn new(out: &'o mut String, options: WriteOptions) -> Self {
        Self {
            out,
            options,
            stack: [Frame::ArrayEmpty; MAX_DEPTH],
            depth: 0,
            root_written: false,
        }
    }

    /// A writer producing no whitespace.
    pub fn compact(out: &'o mut String) -> Self {
        Self::new(out, WriteOptions::COMPACT)
    }

    /// A writer producing indented text with a final line feed.
    pub fn pretty(out: &'o mut String) -> Self {
        Self::new(out, WriteOptions::PRETTY)
    }

    /// How many containers are open.
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    fn top(&mut self) -> Option<&mut Frame> {
        self.depth
            .checked_sub(1)
            .and_then(|index| self.stack.get_mut(index))
    }

    /// Start a new line at the indentation of `level` open containers.
    fn line_break(&mut self, level: usize) {
        let (unit, count) = match self.options.indent {
            Indent::Compact => return,
            Indent::Spaces(count) => (' ', usize::from(count)),
            Indent::Tab => ('\t', 1),
        };
        self.out.push('\n');
        self.out
            .extend(core::iter::repeat_n(unit, count.saturating_mul(level)));
    }

    /// Everything that goes before a value: the comma, the line break,
    /// and the check that a value is allowed here.
    fn before_value(&mut self) -> Result<(), WriteError> {
        let depth = self.depth;
        let Some(top) = self.top() else {
            if self.root_written {
                return Err(WriteError::RootAlreadyWritten);
            }
            self.root_written = true;
            return Ok(());
        };
        match *top {
            Frame::ArrayEmpty => {
                *top = Frame::ArrayFilled;
                self.line_break(depth);
            }
            Frame::ArrayFilled => {
                self.out.push(',');
                self.line_break(depth);
            }
            Frame::ObjectKey => *top = Frame::ObjectFilled,
            Frame::ObjectEmpty | Frame::ObjectFilled => return Err(WriteError::ValueWithoutKey),
        }
        Ok(())
    }

    fn open(&mut self, frame: Frame, bracket: char) -> Result<(), WriteError> {
        if self.depth >= MAX_DEPTH {
            return Err(WriteError::TooDeep { limit: MAX_DEPTH });
        }
        self.before_value()?;
        if let Some(slot) = self.stack.get_mut(self.depth) {
            *slot = frame;
        }
        self.depth += 1;
        self.out.push(bracket);
        Ok(())
    }

    /// Open an object. Members follow as [`key`](Self::key) then a
    /// value.
    ///
    /// # Errors
    ///
    /// [`WriteError::TooDeep`] past the nesting limit, and the errors of
    /// any value (see [`null`](Self::null)).
    pub fn begin_object(&mut self) -> Result<(), WriteError> {
        self.open(Frame::ObjectEmpty, '{')
    }

    /// Open an array.
    ///
    /// # Errors
    ///
    /// As [`begin_object`](Self::begin_object).
    pub fn begin_array(&mut self) -> Result<(), WriteError> {
        self.open(Frame::ArrayEmpty, '[')
    }

    /// Close the innermost object.
    ///
    /// # Errors
    ///
    /// [`WriteError::MismatchedEnd`] if the innermost container is not
    /// an object, [`WriteError::KeyWithoutValue`] if its last key has no
    /// value.
    pub fn end_object(&mut self) -> Result<(), WriteError> {
        match self.top().map(|frame| *frame) {
            Some(Frame::ObjectEmpty) => {}
            Some(Frame::ObjectFilled) => self.line_break(self.depth - 1),
            Some(Frame::ObjectKey) => return Err(WriteError::KeyWithoutValue),
            _ => return Err(WriteError::MismatchedEnd),
        }
        self.depth -= 1;
        self.out.push('}');
        Ok(())
    }

    /// Close the innermost array.
    ///
    /// # Errors
    ///
    /// [`WriteError::MismatchedEnd`] if the innermost container is not
    /// an array.
    pub fn end_array(&mut self) -> Result<(), WriteError> {
        match self.top().map(|frame| *frame) {
            Some(Frame::ArrayEmpty) => {}
            Some(Frame::ArrayFilled) => self.line_break(self.depth - 1),
            _ => return Err(WriteError::MismatchedEnd),
        }
        self.depth -= 1;
        self.out.push(']');
        Ok(())
    }

    /// Write a member name; the member's value must follow.
    ///
    /// The writer does not check names for uniqueness: a name written
    /// twice is written twice, and a reader will take the last.
    ///
    /// # Errors
    ///
    /// [`WriteError::KeyOutsideObject`] if the innermost container is
    /// not an object, [`WriteError::KeyWithoutValue`] if the previous
    /// key is still waiting for its value.
    pub fn key(&mut self, name: &str) -> Result<(), WriteError> {
        let depth = self.depth;
        let Some(top) = self.top() else {
            return Err(WriteError::KeyOutsideObject);
        };
        match *top {
            Frame::ObjectEmpty => {}
            Frame::ObjectFilled => self.out.push(','),
            Frame::ObjectKey => return Err(WriteError::KeyWithoutValue),
            Frame::ArrayEmpty | Frame::ArrayFilled => return Err(WriteError::KeyOutsideObject),
        }
        if let Some(top) = self.top() {
            *top = Frame::ObjectKey;
        }
        self.line_break(depth);
        write_str(self.out, name, self.options.ascii_only);
        self.out.push(':');
        if self.options.indent != Indent::Compact {
            self.out.push(' ');
        }
        Ok(())
    }

    /// Write `null`.
    ///
    /// # Errors
    ///
    /// The errors every value shares: [`WriteError::ValueWithoutKey`]
    /// inside an object with no key written, and
    /// [`WriteError::RootAlreadyWritten`] for a second top-level value.
    pub fn null(&mut self) -> Result<(), WriteError> {
        self.before_value()?;
        self.out.push_str("null");
        Ok(())
    }

    /// Write `true` or `false`.
    ///
    /// # Errors
    ///
    /// As [`null`](Self::null).
    pub fn bool(&mut self, value: bool) -> Result<(), WriteError> {
        self.before_value()?;
        self.out.push_str(if value { "true" } else { "false" });
        Ok(())
    }

    /// Write a string.
    ///
    /// # Errors
    ///
    /// As [`null`](Self::null).
    pub fn str(&mut self, value: &str) -> Result<(), WriteError> {
        self.before_value()?;
        write_str(self.out, value, self.options.ascii_only);
        Ok(())
    }

    /// Write an unsigned whole number, exactly.
    ///
    /// # Errors
    ///
    /// As [`null`](Self::null).
    pub fn u64(&mut self, value: u64) -> Result<(), WriteError> {
        self.before_value()?;
        // Writing an integer into a `String` cannot fail.
        let _ = write!(self.out, "{value}");
        Ok(())
    }

    /// Write a signed whole number, exactly.
    ///
    /// # Errors
    ///
    /// As [`null`](Self::null).
    pub fn i64(&mut self, value: i64) -> Result<(), WriteError> {
        self.before_value()?;
        // Writing an integer into a `String` cannot fail.
        let _ = write!(self.out, "{value}");
        Ok(())
    }

    /// Write a double as the shortest text that reads back to it.
    ///
    /// # Errors
    ///
    /// [`WriteError::NumberNotFinite`] for NaN and the infinities (the
    /// writer is left as it was), and the errors of [`null`](Self::null).
    pub fn f64(&mut self, value: f64) -> Result<(), WriteError> {
        if !value.is_finite() {
            return Err(WriteError::NumberNotFinite);
        }
        self.before_value()?;
        write_f64(self.out, value)
    }

    /// Write a single as the shortest text that reads back to it.
    ///
    /// # Errors
    ///
    /// As [`f64`](Self::f64).
    pub fn f32(&mut self, value: f32) -> Result<(), WriteError> {
        if !value.is_finite() {
            return Err(WriteError::NumberNotFinite);
        }
        self.before_value()?;
        write_f32(self.out, value)
    }

    /// Write a number from its text, verbatim — the lossless way to
    /// carry a number from one document to another.
    ///
    /// # Errors
    ///
    /// [`WriteError::InvalidNumber`] if `text` is not a number by JSON's
    /// grammar (the writer is left as it was), and the errors of
    /// [`null`](Self::null).
    pub fn raw_number(&mut self, text: &str) -> Result<(), WriteError> {
        if !is_number(text) {
            return Err(WriteError::InvalidNumber);
        }
        self.before_value()?;
        self.out.push_str(text);
        Ok(())
    }

    /// Write a value the reader parsed, subtree and all. Numbers are
    /// carried over as they were spelled; member order is kept.
    ///
    /// # Errors
    ///
    /// [`WriteError::TooDeep`] if the subtree would nest past the limit
    /// from where the writer stands, and the errors of
    /// [`null`](Self::null).
    pub fn value(&mut self, value: Value<'_>) -> Result<(), WriteError> {
        // Recursion is bounded: the reader refuses to parse, and this
        // writer refuses to open, more than `MAX_DEPTH` containers.
        match value.kind() {
            Kind::Null => self.null(),
            Kind::Bool => self.bool(value.text() == "true"),
            Kind::Number => self.raw_number(value.text()),
            Kind::String => {
                self.before_value()?;
                // A string-kind value always reads as a string.
                let _ = value
                    .as_str()
                    .map(|text| write_parsed_str(self.out, text, self.options.ascii_only));
                Ok(())
            }
            Kind::Array => {
                self.begin_array()?;
                for element in value.elements().into_iter().flatten() {
                    self.value(element)?;
                }
                self.end_array()
            }
            Kind::Object => {
                self.begin_object()?;
                for (name, member) in value.entries().into_iter().flatten() {
                    self.key_parsed(name)?;
                    self.value(member)?;
                }
                self.end_object()
            }
        }
    }

    /// [`key`](Self::key) for a name the reader parsed.
    fn key_parsed(&mut self, name: Str<'_>) -> Result<(), WriteError> {
        match name.as_plain() {
            Some(plain) => self.key(plain),
            None => self.key(&name.decode()),
        }
    }

    /// Finish the document.
    ///
    /// # Errors
    ///
    /// [`WriteError::Incomplete`] if a container is still open or no
    /// value was written.
    pub fn finish(self) -> Result<(), WriteError> {
        if self.depth != 0 || !self.root_written {
            return Err(WriteError::Incomplete);
        }
        if self.options.trailing_newline {
            self.out.push('\n');
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Json;

    #[test]
    fn a_float_spelling_that_is_not_a_number_is_refused() {
        for text in ["1x5e0", "5", "1e", "1ee1"] {
            let mut out = String::new();
            assert_eq!(
                layout_float(&mut out, text),
                Err(WriteError::NumberNotFinite),
                "{text}"
            );
        }
        let mut out = String::new();
        assert_eq!(layout_float(&mut out, "-1.25e2"), Ok(()));
        assert_eq!(out, "-125.0");
    }

    fn float(value: f64) -> String {
        let mut out = String::new();
        write_f64(&mut out, value).expect("a finite number");
        out
    }

    #[test]
    fn floats_are_shortest_and_read_back_to_the_same_bits() {
        let cases = [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (-2.5, "-2.5"),
            (0.1, "0.1"),
            (1_250_000.0, "1250000.0"),
            (0.000_001, "0.000001"),
            (0.000_000_1, "1e-7"),
            (1e21, "1e21"),
            (1e20, "100000000000000000000.0"),
            (123_456.789, "123456.789"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e308"),
            (1.5e300, "1.5e300"),
        ];
        for (value, expected) in cases {
            assert_eq!(float(value), expected);
        }
        // Whatever the layout, the reader gets the same bits back.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..2000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let value = f64::from_bits(state);
            if !value.is_finite() {
                continue;
            }
            let text = float(value);
            assert!(is_number(&text), "{text}");
            let doc = Json::parse(text.as_bytes()).expect("the writer's number parses");
            let back = doc.root().as_f64().expect("a double");
            assert_eq!(back.to_bits(), value.to_bits(), "{text}");
        }
        let mut single = String::new();
        write_f32(&mut single, 0.1).expect("finite");
        assert_eq!(single, "0.1");
        assert_eq!(
            write_f64(&mut single, f64::NAN),
            Err(WriteError::NumberNotFinite)
        );
        assert_eq!(
            write_f64(&mut single, f64::INFINITY),
            Err(WriteError::NumberNotFinite)
        );
    }

    #[test]
    fn strings_are_escaped_and_read_back_unchanged() {
        let original =
            "quote \" slash \\ tab \t nl \n cr \r bell \u{7} nul \u{0} é 日本 😀 \u{2028}";
        for ascii_only in [false, true] {
            let mut text = String::new();
            write_str(&mut text, original, ascii_only);
            assert!(!ascii_only || text.is_ascii());
            let doc = Json::parse(text.as_bytes()).expect("the writer's string parses");
            assert_eq!(doc.root().as_str().expect("a string").decode(), original);
        }
        let mut text = String::new();
        write_str(&mut text, "a\"b\u{1}😀", true);
        // A character outside the basic plane becomes a surrogate pair.
        let escape = |unit: &str| format!("{}u{unit}", '\\');
        let expected = format!(
            "\"a{}\"b{}{}{}\"",
            '\\',
            escape("0001"),
            escape("d83d"),
            escape("de00")
        );
        assert_eq!(text, expected);
    }

    #[test]
    fn the_writer_lays_out_compact_and_pretty_documents() {
        let build = |writer: &mut Writer<'_>| -> Result<(), WriteError> {
            writer.begin_object()?;
            writer.key("a")?;
            writer.begin_array()?;
            writer.u64(u64::MAX)?;
            writer.i64(i64::MIN)?;
            writer.null()?;
            writer.end_array()?;
            writer.key("b")?;
            writer.begin_object()?;
            writer.end_object()?;
            writer.key("c")?;
            writer.bool(true)?;
            writer.end_object()
        };
        let mut compact = String::new();
        let mut writer = Writer::compact(&mut compact);
        build(&mut writer).expect("a valid sequence");
        writer.finish().expect("complete");
        assert_eq!(
            compact,
            r#"{"a":[18446744073709551615,-9223372036854775808,null],"b":{},"c":true}"#
        );

        let mut pretty = String::new();
        let mut writer = Writer::pretty(&mut pretty);
        build(&mut writer).expect("a valid sequence");
        writer.finish().expect("complete");
        assert_eq!(
            pretty,
            "{\n  \"a\": [\n    18446744073709551615,\n    -9223372036854775808,\n    null\n  ],\n  \"b\": {},\n  \"c\": true\n}\n"
        );
        // Exact integers survive the reader.
        let doc = Json::parse(pretty.as_bytes()).expect("the pretty document parses");
        let a = doc.root().get("a").expect("a");
        assert_eq!(a.index(0).map(Value::as_u64), Some(Ok(u64::MAX)));
        assert_eq!(a.index(1).map(Value::as_i64), Some(Ok(i64::MIN)));

        // Re-emitting a parsed document reproduces the compact form.
        let mut again = String::new();
        let mut writer = Writer::compact(&mut again);
        writer.value(doc.root()).expect("a parsed value");
        writer.finish().expect("complete");
        assert_eq!(again, compact);
    }

    #[test]
    fn misuse_is_refused_by_name() {
        let mut out = String::new();
        let mut writer = Writer::compact(&mut out);
        assert_eq!(writer.key("k"), Err(WriteError::KeyOutsideObject));
        assert_eq!(writer.end_array(), Err(WriteError::MismatchedEnd));
        writer.begin_object().expect("open");
        assert_eq!(writer.u64(1), Err(WriteError::ValueWithoutKey));
        writer.key("k").expect("key");
        assert_eq!(writer.key("again"), Err(WriteError::KeyWithoutValue));
        assert_eq!(writer.end_object(), Err(WriteError::KeyWithoutValue));
        assert_eq!(writer.f64(f64::NAN), Err(WriteError::NumberNotFinite));
        assert_eq!(writer.raw_number("01"), Err(WriteError::InvalidNumber));
        writer.raw_number("-1.50e+3").expect("a number");
        assert_eq!(writer.end_array(), Err(WriteError::MismatchedEnd));
        writer.end_object().expect("close");
        assert_eq!(writer.null(), Err(WriteError::RootAlreadyWritten));
        writer.finish().expect("complete");
        assert_eq!(out, r#"{"k":-1.50e+3}"#);

        let mut out = String::new();
        let mut writer = Writer::compact(&mut out);
        writer.begin_array().expect("open");
        assert_eq!(writer.finish(), Err(WriteError::Incomplete));

        // The writer nests exactly as deep as the reader reads.
        let mut deep = String::new();
        let mut writer = Writer::compact(&mut deep);
        for _ in 0..MAX_DEPTH {
            writer.begin_array().expect("within the limit");
        }
        assert_eq!(
            writer.begin_array(),
            Err(WriteError::TooDeep { limit: MAX_DEPTH })
        );
        for _ in 0..MAX_DEPTH {
            writer.end_array().expect("close");
        }
        writer.finish().expect("complete");
        assert!(Json::parse(deep.as_bytes()).is_ok());

        for bad in ["", "-", "1.", ".5", "1e", "+1", "0x10", "1 ", "NaN"] {
            assert!(!is_number(bad), "{bad:?}");
        }
        for good in ["0", "-0", "10", "1.5", "1E5", "1e-5", "-0.0e+0"] {
            assert!(is_number(good), "{good:?}");
        }
    }
}
