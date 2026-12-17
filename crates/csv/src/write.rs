//! Writing tables the reader — and any RFC 4180 reader — will read back.

use core::fmt::{self, Write as _};

/// How records end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Terminator {
    /// Carriage return and line feed, as RFC 4180 specifies.
    #[default]
    Crlf,
    /// A line feed alone.
    Lf,
}

/// Which fields are written in quotes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quoting {
    /// Only fields that would otherwise be misread: those containing the
    /// delimiter, a quote or a line end, and those with leading or
    /// trailing spaces (which a trimming reader would otherwise eat).
    #[default]
    Necessary,
    /// Every field.
    Always,
}

/// How a table is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// The byte between fields. ASCII.
    pub delimiter: u8,
    /// The byte that quotes a field. ASCII.
    pub quote: u8,
    /// How records end.
    pub terminator: Terminator,
    /// Which fields are quoted.
    pub quoting: Quoting,
    /// Whether the output starts with a UTF-8 byte-order mark, which
    /// some spreadsheet programs need to recognise the encoding.
    pub bom: bool,
    /// The comment prefix of the reader this table is meant for. A
    /// record whose first field starts with it is written with that
    /// field quoted, so the reader takes the line as data instead of
    /// skipping it.
    pub comment: Option<&'static str>,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            quote: b'"',
            terminator: Terminator::Crlf,
            quoting: Quoting::Necessary,
            bom: false,
            comment: None,
        }
    }
}

/// Builds a table as text, one field at a time.
///
/// The writer owns its output and a small scratch buffer, so writing a
/// field allocates only when the output itself has to grow.
#[derive(Clone, Debug)]
pub struct Writer {
    out: String,
    scratch: String,
    options: WriteOptions,
    /// Fields written to the record in progress.
    fields_in_row: usize,
    /// Whether the only field so far in this record was written as
    /// nothing at all.
    lone_empty: bool,
}

impl Default for Writer {
    fn default() -> Self {
        Self::new(WriteOptions::default())
    }
}

impl Writer {
    /// Start an empty table. A non-ASCII delimiter or quote is replaced
    /// by the default one, since either would corrupt the encoding.
    #[must_use]
    pub fn new(mut options: WriteOptions) -> Self {
        if !options.delimiter.is_ascii() {
            options.delimiter = b',';
        }
        if !options.quote.is_ascii() || options.quote == options.delimiter {
            options.quote = b'"';
        }
        let mut out = String::new();
        if options.bom {
            out.push('\u{FEFF}');
        }
        Self {
            out,
            scratch: String::new(),
            options,
            fields_in_row: 0,
            lone_empty: false,
        }
    }

    fn needs_quotes(&self, text: &str) -> bool {
        if self.options.quoting == Quoting::Always {
            return true;
        }
        let bytes = text.as_bytes();
        let edge_blank = |byte: Option<&u8>| matches!(byte, Some(b' ' | b'\t'));
        let looks_like_comment = self.fields_in_row == 0
            && self
                .options
                .comment
                .is_some_and(|prefix| !prefix.is_empty() && text.starts_with(prefix));
        // A reader skips a byte-order mark at the start of its input, so
        // a field that starts with U+FEFF is quoted wherever a record
        // starts (the first record is where it matters).
        let looks_like_bom = self.fields_in_row == 0 && text.starts_with('\u{FEFF}');
        looks_like_comment
            || looks_like_bom
            || edge_blank(bytes.first())
            || edge_blank(bytes.last())
            || bytes.iter().any(|&byte| {
                byte == self.options.delimiter
                    || byte == self.options.quote
                    || byte == b'\n'
                    || byte == b'\r'
            })
    }

    /// Append one field to the record in progress.
    pub fn field(&mut self, text: &str) -> &mut Self {
        if self.fields_in_row > 0 {
            self.out.push(char::from(self.options.delimiter));
        }
        let quote = char::from(self.options.quote);
        if self.needs_quotes(text) {
            self.out.push(quote);
            let mut rest = text;
            while let Some(at) = rest.find(quote) {
                let (head, tail) = rest.split_at(at + 1);
                self.out.push_str(head);
                self.out.push(quote);
                rest = tail;
            }
            self.out.push_str(rest);
            self.out.push(quote);
            self.lone_empty = false;
        } else {
            self.out.push_str(text);
            self.lone_empty = self.fields_in_row == 0 && text.is_empty();
        }
        self.fields_in_row += 1;
        self
    }

    /// Append one field holding `value` as its `Display` text.
    pub fn display(&mut self, value: impl fmt::Display) -> &mut Self {
        let mut scratch = core::mem::take(&mut self.scratch);
        scratch.clear();
        // Writing into a `String` cannot fail; a `Display` that reports
        // failure anyway leaves whatever it managed to write.
        let _ = write!(scratch, "{value}");
        self.field(&scratch);
        self.scratch = scratch;
        self
    }

    /// End the record in progress.
    ///
    /// A record whose only field is empty is written as `""`, because a
    /// blank line would be skipped by a reader rather than read back as
    /// that record. A record with no fields at all is written the same
    /// way — CSV cannot hold an empty record — and reads back as one
    /// empty field.
    pub fn end_row(&mut self) -> &mut Self {
        if self.fields_in_row == 0 || (self.fields_in_row == 1 && self.lone_empty) {
            let quote = char::from(self.options.quote);
            self.out.push(quote);
            self.out.push(quote);
        }
        self.out.push_str(match self.options.terminator {
            Terminator::Crlf => "\r\n",
            Terminator::Lf => "\n",
        });
        self.fields_in_row = 0;
        self.lone_empty = false;
        self
    }

    /// Append a whole record.
    pub fn row<I, S>(&mut self, fields: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for field in fields {
            self.field(field.as_ref());
        }
        self.end_row()
    }

    /// The table written so far.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.out
    }

    /// The finished table. A record still in progress is ended first.
    #[must_use]
    pub fn finish(mut self) -> String {
        if self.fields_in_row > 0 {
            self.end_row();
        }
        self.out
    }
}
