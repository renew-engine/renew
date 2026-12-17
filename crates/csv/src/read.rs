//! The streaming reader and the whole-table convenience built on it.

use crate::error::CsvError;
use crate::field::FromField;
use std::collections::{BTreeMap, btree_map};

/// Which fields have surrounding spaces and tabs removed.
///
/// Trimming only ever touches whitespace *outside* quotes: a quoted
/// field keeps every character between its quotes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trim {
    /// Nothing is trimmed (RFC 4180: spaces are part of a field).
    #[default]
    None,
    /// Only the header row is trimmed.
    Headers,
    /// Only data records are trimmed.
    Fields,
    /// Header and data records are trimmed.
    All,
}

/// What the reader does with input that breaks the rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Refuse it, naming the line.
    #[default]
    Strict,
    /// Read as much sense into it as there is: ragged rows are returned
    /// as they are, stray quotes are literal, an unterminated quote ends
    /// at the end of the input, invalid UTF-8 becomes U+FFFD, and the
    /// first of two identically named columns wins. The last two change
    /// what the table says, and [`Reader::repairs`] reports them.
    Tolerant,
}

/// How a table is spelled.
///
/// The default is RFC 4180 with a header row: comma, double quote, no
/// comments, no trimming, strict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The byte between fields. ASCII.
    pub delimiter: u8,
    /// The byte that quotes a field, doubled to stand for itself inside
    /// one. `None` makes quotes ordinary characters.
    pub quote: Option<u8>,
    /// A line starting with this text is skipped (`"#"`, `"//"`).
    pub comment: Option<&'static str>,
    /// Whether the first record names the columns.
    pub has_header: bool,
    /// Which fields lose surrounding spaces and tabs.
    pub trim: Trim,
    /// Refuse malformed input or read around it.
    pub mode: Mode,
    /// Whether blank lines are skipped rather than read as a record with
    /// one empty field.
    pub skip_empty_lines: bool,
    /// The most fields one record may have.
    pub max_fields: usize,
    /// The most bytes one field may hold.
    pub max_field_len: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self::new()
    }
}

impl Options {
    /// RFC 4180 with a header row.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            delimiter: b',',
            quote: Some(b'"'),
            comment: None,
            has_header: true,
            trim: Trim::None,
            mode: Mode::Strict,
            skip_empty_lines: true,
            max_fields: 65_536,
            max_field_len: 16 * 1024 * 1024,
        }
    }

    /// Tab-separated values with a header row.
    #[must_use]
    pub const fn tsv() -> Self {
        Self::new().delimiter(b'\t')
    }

    /// Semicolon-separated values, as spreadsheet programs export where
    /// the comma is the decimal separator.
    #[must_use]
    pub const fn semicolon() -> Self {
        Self::new().delimiter(b';')
    }

    /// Set the field delimiter.
    #[must_use]
    pub const fn delimiter(mut self, delimiter: u8) -> Self {
        self.delimiter = delimiter;
        self
    }

    /// Set the quote character, or disable quoting with `None`.
    #[must_use]
    pub const fn quote(mut self, quote: Option<u8>) -> Self {
        self.quote = quote;
        self
    }

    /// Skip lines starting with `prefix`.
    #[must_use]
    pub const fn comment(mut self, prefix: &'static str) -> Self {
        self.comment = Some(prefix);
        self
    }

    /// Say whether the first record is a header.
    #[must_use]
    pub const fn has_header(mut self, has_header: bool) -> Self {
        self.has_header = has_header;
        self
    }

    /// Set which fields are trimmed.
    #[must_use]
    pub const fn trim(mut self, trim: Trim) -> Self {
        self.trim = trim;
        self
    }

    /// Set strict or tolerant reading.
    #[must_use]
    pub const fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Read around malformed input instead of refusing it.
    #[must_use]
    pub const fn tolerant(self) -> Self {
        self.mode(Mode::Tolerant)
    }

    /// Say whether blank lines are skipped.
    #[must_use]
    pub const fn skip_empty_lines(mut self, skip: bool) -> Self {
        self.skip_empty_lines = skip;
        self
    }

    fn validate(&self) -> Result<(), CsvError> {
        let invalid = |reason| Err(CsvError::InvalidOptions { reason });
        let line_end = |byte: u8| byte == b'\n' || byte == b'\r';
        if !self.delimiter.is_ascii() || line_end(self.delimiter) {
            return invalid("the delimiter must be an ASCII character other than a line end");
        }
        if let Some(quote) = self.quote {
            if !quote.is_ascii() || line_end(quote) {
                return invalid("the quote must be an ASCII character other than a line end");
            }
            if quote == self.delimiter {
                return invalid("the quote and the delimiter are the same character");
            }
        }
        if self.comment.is_some_and(str::is_empty) {
            return invalid("the comment prefix is empty");
        }
        Ok(())
    }
}

/// Strip a UTF-8 byte-order mark, if the input starts with one.
fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

const fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// How many line feeds `bytes` holds.
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().map(|&byte| usize::from(byte == b'\n')).sum()
}

/// What tolerant reading has read around so far that changes what the
/// table says — as opposed to a stray quote or a short row, which are
/// how spreadsheets write: a caller that must not take damage for data
/// checks these and refuses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Repairs {
    /// The line of a quote that was never closed: the field it opened
    /// ran to the end of the input, swallowing every record after it.
    pub unterminated_quote: Option<usize>,
    /// The first place invalid UTF-8 was replaced with U+FFFD, as
    /// (line, column): usually a table saved in a legacy encoding.
    pub invalid_utf8: Option<(usize, usize)>,
}

impl Repairs {
    /// The strict-mode error for the first repair, if there was one.
    #[must_use]
    pub const fn to_error(&self) -> Option<CsvError> {
        match (self.unterminated_quote, self.invalid_utf8) {
            (Some(line), _) => Some(CsvError::UnterminatedQuote { line }),
            (None, Some((line, column))) => Some(CsvError::InvalidUtf8 { line, column }),
            (None, None) => None,
        }
    }
}

/// A streaming reader over a table held in memory.
///
/// Each call to [`next_row`](Self::next_row) decodes one record into a
/// scratch buffer the reader keeps and reuses, so reading a table
/// allocates nothing per field and nothing per record once the scratch
/// has grown to the widest record.
#[derive(Debug)]
pub struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    /// 1-based line the cursor is on.
    line: usize,
    options: Options,
    headers: Vec<String>,
    /// Field count every record is held to in strict mode.
    expected: Option<usize>,
    /// Data records handed out so far.
    record: usize,
    /// Whether fields of the record being read are trimmed.
    trimming: bool,
    /// The current record's fields, decoded, end to end.
    text: String,
    /// Where each field of the current record ends in `text`.
    ends: Vec<usize>,
    /// Whether each field of the current record was quoted.
    quoted: Vec<bool>,
    /// Line the current record starts on.
    row_line: usize,
    /// Where the field being read starts in `text`.
    field_start: usize,
    /// What tolerant mode has read around.
    repairs: Repairs,
}

impl<'a> Reader<'a> {
    /// Start reading `bytes`. A UTF-8 byte-order mark is skipped, and
    /// with [`Options::has_header`] the first record is read as the
    /// column names.
    ///
    /// # Errors
    ///
    /// [`CsvError::InvalidOptions`] for contradictory options, and any
    /// refusal the header record itself earns —
    /// [`CsvError::MissingHeader`] and [`CsvError::DuplicateHeader`]
    /// among them in strict mode.
    pub fn new(bytes: &'a [u8], options: Options) -> Result<Self, CsvError> {
        options.validate()?;
        let mut reader = Self {
            src: strip_bom(bytes),
            pos: 0,
            line: 1,
            options,
            headers: Vec::new(),
            expected: None,
            record: 0,
            trimming: matches!(options.trim, Trim::Headers | Trim::All),
            text: String::new(),
            ends: Vec::new(),
            quoted: Vec::new(),
            row_line: 1,
            field_start: 0,
            repairs: Repairs::default(),
        };
        if options.has_header {
            if reader.read_record()? {
                reader.take_headers()?;
            } else if options.mode == Mode::Strict {
                return Err(CsvError::MissingHeader);
            }
        }
        reader.trimming = matches!(options.trim, Trim::Fields | Trim::All);
        Ok(reader)
    }

    fn take_headers(&mut self) -> Result<(), CsvError> {
        // Names seen so far, with the 1-based column each first appeared
        // in: one lookup per header, so a wide header row costs
        // n log n, not n².
        let mut first_of: BTreeMap<&str, usize> = BTreeMap::new();
        let mut headers = Vec::with_capacity(self.ends.len());
        let mut start = 0;
        for &end in &self.ends {
            let name = self.text.get(start..end).unwrap_or("");
            let column = headers.len() + 1;
            match first_of.entry(name) {
                btree_map::Entry::Occupied(first) if self.options.mode == Mode::Strict => {
                    return Err(CsvError::DuplicateHeader {
                        name: name.to_owned(),
                        first: *first.get(),
                        second: column,
                    });
                }
                btree_map::Entry::Occupied(_) => {}
                btree_map::Entry::Vacant(slot) => {
                    slot.insert(column);
                }
            }
            headers.push(name.to_owned());
            start = end;
        }
        self.expected = Some(headers.len());
        self.headers = headers;
        Ok(())
    }

    /// The column names, in order. Empty without a header row.
    #[must_use]
    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    /// What tolerant mode has read around so far (always empty in strict
    /// mode, which refuses instead). Check it after the last row to
    /// refuse a table that is damaged rather than merely loose.
    #[must_use]
    pub const fn repairs(&self) -> Repairs {
        self.repairs
    }

    /// The 0-based index of the column named exactly `name`.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|header| header == name)
    }

    /// The 0-based index of the column named `name`, ignoring ASCII
    /// letter case.
    #[must_use]
    pub fn column_ignore_case(&self, name: &str) -> Option<usize> {
        self.headers
            .iter()
            .position(|header| header.eq_ignore_ascii_case(name))
    }

    /// The 0-based index of the column named exactly `name`.
    ///
    /// # Errors
    ///
    /// [`CsvError::UnknownColumn`] if the header has no such column.
    pub fn require_column(&self, name: &str) -> Result<usize, CsvError> {
        self.column(name).ok_or_else(|| CsvError::UnknownColumn {
            name: name.to_owned(),
        })
    }

    /// The 0-based indices of several columns at once, in the order
    /// asked for.
    ///
    /// # Errors
    ///
    /// [`CsvError::UnknownColumn`] naming the first one the header does
    /// not have.
    pub fn columns<const N: usize>(&self, names: [&str; N]) -> Result<[usize; N], CsvError> {
        let mut indices = [0_usize; N];
        for (slot, name) in indices.iter_mut().zip(names) {
            *slot = self.require_column(name)?;
        }
        Ok(indices)
    }

    /// The 1-based line the next record will start on.
    #[must_use]
    pub const fn line(&self) -> usize {
        self.line
    }

    /// Read the next data record, or `None` at the end of the input.
    ///
    /// The row borrows the reader's scratch buffer, so it must be
    /// finished with before the next call.
    ///
    /// # Errors
    ///
    /// Any [`CsvError`] the record earns; in strict mode that includes
    /// [`CsvError::RaggedRow`] for a record whose field count differs
    /// from the header's (or the first record's).
    pub fn next_row(&mut self) -> Result<Option<Row<'_>>, CsvError> {
        if !self.read_record()? {
            return Ok(None);
        }
        self.record += 1;
        let found = self.ends.len();
        match self.expected {
            None => self.expected = Some(found),
            Some(expected) if expected != found && self.options.mode == Mode::Strict => {
                return Err(CsvError::RaggedRow {
                    line: self.row_line,
                    expected,
                    found,
                });
            }
            Some(_) => {}
        }
        Ok(Some(Row {
            text: &self.text,
            ends: &self.ends,
            quoted: &self.quoted,
            headers: &self.headers,
            line: self.row_line,
            record: self.record,
        }))
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn rest(&self) -> &'a [u8] {
        self.src.get(self.pos..).unwrap_or(&[])
    }

    fn strict(&self) -> bool {
        self.options.mode == Mode::Strict
    }

    /// Step over one line end (LF, CRLF or a bare CR) if the cursor is
    /// on one.
    fn eat_line_end(&mut self) {
        match self.peek() {
            Some(b'\r') => {
                self.pos += 1;
                if self.peek() == Some(b'\n') {
                    self.pos += 1;
                }
                self.line += 1;
            }
            Some(b'\n') => {
                self.pos += 1;
                self.line += 1;
            }
            _ => {}
        }
    }

    /// Skip comment lines and blank lines; answers whether a record
    /// starts at the cursor.
    fn skip_to_record(&mut self) -> bool {
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return false;
            }
            let line_len = rest
                .iter()
                .position(|&byte| byte == b'\n' || byte == b'\r')
                .unwrap_or(rest.len());
            let line = rest.get(..line_len).unwrap_or(&[]);
            let is_comment = self
                .options
                .comment
                .is_some_and(|prefix| line.starts_with(prefix.as_bytes()));
            let is_empty = self.options.skip_empty_lines
                && (line.is_empty()
                    || (self.trimming && line.iter().all(|&byte| self.trims(byte))));
            if !(is_comment || is_empty) {
                return true;
            }
            self.pos += line_len;
            self.eat_line_end();
        }
    }

    /// Decode one record into the scratch buffers. `false` at the end of
    /// the input.
    fn read_record(&mut self) -> Result<bool, CsvError> {
        if !self.skip_to_record() {
            return Ok(false);
        }
        self.text.clear();
        self.ends.clear();
        self.quoted.clear();
        self.row_line = self.line;
        while self.read_field()? {}
        Ok(true)
    }

    /// Whether `byte` is whitespace that trimming removes. The delimiter
    /// never is, even when it is a tab or a space: in a tab-separated
    /// table a tab ends a field, it does not pad one.
    fn trims(&self, byte: u8) -> bool {
        is_blank(byte) && byte != self.options.delimiter
    }

    fn skip_blanks(&mut self) {
        while self.peek().is_some_and(|byte| self.trims(byte)) {
            self.pos += 1;
        }
    }

    /// Append `bytes` to the current field — refused before anything is
    /// copied if the field would grow past `max_field_len`.
    fn push(&mut self, bytes: &[u8], column: usize) -> Result<(), CsvError> {
        let field_len = self.text.len() - self.field_start;
        if field_len.saturating_add(bytes.len()) > self.options.max_field_len {
            return Err(CsvError::FieldTooLong {
                line: self.line,
                column,
                limit: self.options.max_field_len,
            });
        }
        match core::str::from_utf8(bytes) {
            Ok(text) => self.text.push_str(text),
            Err(error) => {
                // The line of the bad byte itself: a quoted field may
                // span lines.
                let line =
                    self.line + count_newlines(bytes.get(..error.valid_up_to()).unwrap_or(&[]));
                if self.strict() {
                    return Err(CsvError::InvalidUtf8 { line, column });
                }
                self.repairs.invalid_utf8.get_or_insert((line, column));
                for chunk in bytes.utf8_chunks() {
                    self.text.push_str(chunk.valid());
                    if !chunk.invalid().is_empty() {
                        self.text.push('\u{FFFD}');
                    }
                }
            }
        }
        Ok(())
    }

    /// The body of a quoted field, cursor just past the opening quote.
    fn read_quoted(&mut self, quote: u8, column: usize) -> Result<(), CsvError> {
        let opened_on = self.line;
        loop {
            let rest = self.rest();
            let Some(at) = rest.iter().position(|&byte| byte == quote) else {
                if self.strict() {
                    return Err(CsvError::UnterminatedQuote { line: opened_on });
                }
                self.repairs.unterminated_quote.get_or_insert(opened_on);
                self.push(rest, column)?;
                self.line += count_newlines(rest);
                self.pos = self.src.len();
                return Ok(());
            };
            let segment = rest.get(..at).unwrap_or(&[]);
            self.push(segment, column)?;
            self.line += count_newlines(segment);
            self.pos += at + 1;
            if self.peek() == Some(quote) {
                // A doubled quote stands for one.
                self.text.push(char::from(quote));
                self.pos += 1;
            } else {
                return Ok(());
            }
        }
    }

    /// Decode one field; answers whether another field follows in the
    /// same record.
    fn read_field(&mut self) -> Result<bool, CsvError> {
        let column = self.ends.len() + 1;
        if column > self.options.max_fields {
            return Err(CsvError::TooManyFields {
                line: self.row_line,
                limit: self.options.max_fields,
            });
        }
        let field_start = self.text.len();
        self.field_start = field_start;
        let delimiter = self.options.delimiter;
        if self.trimming {
            self.skip_blanks();
        }

        let mut quoted = false;
        if let Some(quote) = self.options.quote
            && self.peek() == Some(quote)
        {
            quoted = true;
            self.pos += 1;
            self.read_quoted(quote, column)?;
            if self.trimming {
                self.skip_blanks();
            }
            let at_end = self
                .peek()
                .is_none_or(|byte| byte == delimiter || byte == b'\n' || byte == b'\r');
            if !at_end && self.strict() {
                return Err(CsvError::TextAfterQuote {
                    line: self.line,
                    column,
                });
            }
        }

        // The unquoted body — or, in tolerant mode, whatever trails a
        // closing quote, kept as written.
        let rest = self.rest();
        let stray_quote = if self.strict() && !quoted {
            self.options.quote
        } else {
            None
        };
        let mut len = rest.len();
        for (index, &byte) in rest.iter().enumerate() {
            if byte == delimiter || byte == b'\n' || byte == b'\r' {
                len = index;
                break;
            }
            if Some(byte) == stray_quote {
                return Err(CsvError::QuoteInUnquotedField {
                    line: self.line,
                    column,
                });
            }
        }
        let mut body = rest.get(..len).unwrap_or(&[]);
        if self.trimming && !quoted {
            while let Some((&last, head)) = body.split_last() {
                if !self.trims(last) {
                    break;
                }
                body = head;
            }
        }
        self.push(body, column)?;
        self.pos += len;

        if self.text.len() - field_start > self.options.max_field_len {
            return Err(CsvError::FieldTooLong {
                line: self.line,
                column,
                limit: self.options.max_field_len,
            });
        }
        self.ends.push(self.text.len());
        self.quoted.push(quoted);

        if self.peek() == Some(delimiter) {
            self.pos += 1;
            Ok(true)
        } else {
            self.eat_line_end();
            Ok(false)
        }
    }
}

/// One record, borrowed from the reader that decoded it.
#[derive(Clone, Copy, Debug)]
pub struct Row<'r> {
    text: &'r str,
    ends: &'r [usize],
    quoted: &'r [bool],
    headers: &'r [String],
    line: usize,
    record: usize,
}

/// The text between two field ends.
fn span<'t>(text: &'t str, ends: &[usize], index: usize) -> Option<&'t str> {
    let end = *ends.get(index)?;
    let start = match index.checked_sub(1) {
        Some(previous) => *ends.get(previous)?,
        None => 0,
    };
    text.get(start..end)
}

/// Shorten a field for an error message.
fn excerpt(text: &str) -> String {
    const LIMIT: usize = 64;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let mut cut = LIMIT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", text.get(..cut).unwrap_or(""))
}

fn invalid_field<T: FromField>(
    line: usize,
    column: usize,
    headers: &[String],
    text: &str,
) -> CsvError {
    CsvError::InvalidField {
        line,
        column: column + 1,
        header: headers.get(column).cloned(),
        expected: T::EXPECTED,
        text: excerpt(text),
    }
}

impl<'r> Row<'r> {
    /// How many fields the record has.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether the record has no fields (it never has: a record is at
    /// least one field).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The 1-based line of the input this record starts on.
    #[must_use]
    pub const fn line(&self) -> usize {
        self.line
    }

    /// The 1-based number of this record among the data records (the
    /// header is not counted).
    #[must_use]
    pub const fn record(&self) -> usize {
        self.record
    }

    /// The field at 0-based `column`, or `None` if the record is
    /// shorter.
    #[must_use]
    pub fn get(&self, column: usize) -> Option<&'r str> {
        span(self.text, self.ends, column)
    }

    /// The field at 0-based `column`.
    ///
    /// # Errors
    ///
    /// [`CsvError::MissingField`] if the record is shorter.
    pub fn field(&self, column: usize) -> Result<&'r str, CsvError> {
        self.get(column).ok_or(CsvError::MissingField {
            line: self.line,
            column: column + 1,
        })
    }

    /// Whether the field at `column` was written in quotes, which is
    /// what tells an empty string (`""`) from an absent value.
    #[must_use]
    pub fn was_quoted(&self, column: usize) -> bool {
        self.quoted.get(column).copied().unwrap_or(false)
    }

    /// The field at `column` as a `T`.
    ///
    /// # Errors
    ///
    /// [`CsvError::MissingField`] if the record is shorter, and
    /// [`CsvError::InvalidField`] — naming the line, the column and its
    /// header — if the text is not a `T`.
    pub fn parse<T: FromField>(&self, column: usize) -> Result<T, CsvError> {
        let text = self.field(column)?;
        T::from_field(text).ok_or_else(|| invalid_field::<T>(self.line, column, self.headers, text))
    }

    /// The field at `column` as a `T`, or `default` when the field is
    /// empty or the record is too short to have it.
    ///
    /// # Errors
    ///
    /// [`CsvError::InvalidField`] if the field has text that is not a
    /// `T`.
    pub fn parse_or<T: FromField>(&self, column: usize, default: T) -> Result<T, CsvError> {
        match self.get(column) {
            None => Ok(default),
            Some(text) if text.trim().is_empty() => Ok(default),
            Some(text) => T::from_field(text)
                .ok_or_else(|| invalid_field::<T>(self.line, column, self.headers, text)),
        }
    }

    /// The fields, in order.
    pub fn iter(&self) -> impl Iterator<Item = &'r str> + use<'r> {
        let (text, ends) = (self.text, self.ends);
        (0..ends.len()).map(move |index| span(text, ends, index).unwrap_or(""))
    }
}

/// Where one record of a [`Table`] lives.
#[derive(Clone, Copy, Debug)]
struct RowSpan {
    /// Index of the record's first field among all fields.
    first: usize,
    /// How many fields the record has.
    fields: usize,
    /// Line the record starts on.
    line: usize,
}

/// A whole table held in memory: one text arena, one offset per field.
#[derive(Clone, Debug, Default)]
pub struct Table {
    headers: Vec<String>,
    text: String,
    ends: Vec<usize>,
    rows: Vec<RowSpan>,
    width: usize,
}

impl Table {
    /// Read every record of `bytes`.
    ///
    /// # Errors
    ///
    /// The first [`CsvError`] the input earns.
    pub fn parse(bytes: &[u8], options: Options) -> Result<Self, CsvError> {
        let mut reader = Reader::new(bytes, options)?;
        let mut table = Self {
            headers: reader.headers().to_vec(),
            width: reader.headers().len(),
            ..Self::default()
        };
        while let Some(row) = reader.next_row()? {
            let base = table.text.len();
            table.rows.push(RowSpan {
                first: table.ends.len(),
                fields: row.len(),
                line: row.line(),
            });
            table.width = table.width.max(row.len());
            table.text.push_str(row.text);
            table.ends.extend(row.ends.iter().map(|end| base + end));
        }
        Ok(table)
    }

    /// The column names, in order. Empty without a header row.
    #[must_use]
    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    /// The 0-based index of the column named exactly `name`.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|header| header == name)
    }

    /// The 0-based index of the column named exactly `name`.
    ///
    /// # Errors
    ///
    /// [`CsvError::UnknownColumn`] if the header has no such column.
    pub fn require_column(&self, name: &str) -> Result<usize, CsvError> {
        self.column(name).ok_or_else(|| CsvError::UnknownColumn {
            name: name.to_owned(),
        })
    }

    /// The 0-based indices of several columns at once, in the order
    /// asked for.
    ///
    /// # Errors
    ///
    /// [`CsvError::UnknownColumn`] naming the first one the header does
    /// not have.
    pub fn columns<const N: usize>(&self, names: [&str; N]) -> Result<[usize; N], CsvError> {
        let mut indices = [0_usize; N];
        for (slot, name) in indices.iter_mut().zip(names) {
            *slot = self.require_column(name)?;
        }
        Ok(indices)
    }

    /// How many data records the table has.
    #[must_use]
    pub const fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The field count of the widest record (or of the header, if that
    /// is wider).
    #[must_use]
    pub const fn column_count(&self) -> usize {
        self.width
    }

    /// The field at 0-based `row` and `column`.
    #[must_use]
    pub fn get(&self, row: usize, column: usize) -> Option<&str> {
        let record = self.rows.get(row)?;
        if column >= record.fields {
            return None;
        }
        let index = record.first + column;
        let end = *self.ends.get(index)?;
        let start = match index.checked_sub(1) {
            Some(previous) => *self.ends.get(previous)?,
            None => 0,
        };
        self.text.get(start..end)
    }

    /// The field at 0-based `row` in the column named `column`.
    #[must_use]
    pub fn get_by_name(&self, row: usize, column: &str) -> Option<&str> {
        self.get(row, self.column(column)?)
    }

    /// The 1-based line of the input that record `row` starts on (0 for
    /// a row the table does not have).
    #[must_use]
    pub fn line_of(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |record| record.line)
    }

    /// The field at `row` and `column` as a `T`.
    ///
    /// # Errors
    ///
    /// [`CsvError::MissingField`] if there is no such field, and
    /// [`CsvError::InvalidField`] if its text is not a `T`.
    pub fn parse_at<T: FromField>(&self, row: usize, column: usize) -> Result<T, CsvError> {
        let line = self.line_of(row);
        let text = self.get(row, column).ok_or(CsvError::MissingField {
            line,
            column: column + 1,
        })?;
        T::from_field(text).ok_or_else(|| invalid_field::<T>(line, column, &self.headers, text))
    }

    /// The fields of record `row`, in order (nothing for a row the table
    /// does not have).
    pub fn row(&self, row: usize) -> impl Iterator<Item = &str> {
        let fields = self.rows.get(row).map_or(0, |record| record.fields);
        (0..fields).map(move |column| self.get(row, column).unwrap_or(""))
    }
}
