//! Every way a table can be refused, each naming where.

use core::fmt;

/// Why a table was refused.
///
/// Lines and columns are 1-based: `line` is the physical line of the
/// input the record starts on (a quoted field may span several), and
/// `column` is the field's position in its record.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CsvError {
    /// The options contradict each other (the reason says how).
    InvalidOptions {
        /// What is wrong with them.
        reason: &'static str,
    },
    /// A quoted field was opened on `line` and never closed.
    UnterminatedQuote {
        /// Line the quote was opened on.
        line: usize,
    },
    /// Characters follow a closing quote before the next delimiter.
    TextAfterQuote {
        /// Line of the offending field.
        line: usize,
        /// Field position in its record.
        column: usize,
    },
    /// A quote character appears inside a field that did not start with
    /// one.
    QuoteInUnquotedField {
        /// Line of the offending field.
        line: usize,
        /// Field position in its record.
        column: usize,
    },
    /// A record has a different number of fields from the header (or,
    /// without a header, from the first record).
    RaggedRow {
        /// Line the record starts on.
        line: usize,
        /// Fields every record must have.
        expected: usize,
        /// Fields this record has.
        found: usize,
    },
    /// A field is not valid UTF-8.
    InvalidUtf8 {
        /// Line of the offending field.
        line: usize,
        /// Field position in its record.
        column: usize,
    },
    /// Two header cells carry the same name.
    DuplicateHeader {
        /// The repeated name.
        name: String,
        /// Column of its first appearance.
        first: usize,
        /// Column of the repeat.
        second: usize,
    },
    /// A header row was asked for and the input has no records.
    MissingHeader,
    /// A column was looked up by a name the header does not have.
    UnknownColumn {
        /// The name asked for.
        name: String,
    },
    /// A record is too short to have the field asked for.
    MissingField {
        /// Line the record starts on.
        line: usize,
        /// Field position asked for.
        column: usize,
    },
    /// A field's text is not a value of the type asked for.
    InvalidField {
        /// Line the record starts on.
        line: usize,
        /// Field position in its record.
        column: usize,
        /// The column's header name, where the table has one.
        header: Option<String>,
        /// What the caller asked for, in words.
        expected: &'static str,
        /// The field's text (shortened if very long).
        text: String,
    },
    /// A record has more fields than [`Options::max_fields`](crate::Options::max_fields).
    TooManyFields {
        /// Line the record starts on.
        line: usize,
        /// The limit that was exceeded.
        limit: usize,
    },
    /// A field is longer than [`Options::max_field_len`](crate::Options::max_field_len).
    FieldTooLong {
        /// Line of the offending field.
        line: usize,
        /// Field position in its record.
        column: usize,
        /// The limit that was exceeded, in bytes.
        limit: usize,
    },
}

impl fmt::Display for CsvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOptions { reason } => write!(f, "invalid options: {reason}"),
            Self::UnterminatedQuote { line } => {
                write!(f, "line {line}: a quoted field is never closed")
            }
            Self::TextAfterQuote { line, column } => write!(
                f,
                "line {line}, column {column}: text follows the closing quote"
            ),
            Self::QuoteInUnquotedField { line, column } => write!(
                f,
                "line {line}, column {column}: a quote inside an unquoted field"
            ),
            Self::RaggedRow {
                line,
                expected,
                found,
            } => write!(
                f,
                "line {line}: the record has {found} fields where {expected} are required"
            ),
            Self::InvalidUtf8 { line, column } => {
                write!(f, "line {line}, column {column}: the field is not UTF-8")
            }
            Self::DuplicateHeader {
                name,
                first,
                second,
            } => write!(
                f,
                "the header names {name:?} twice, in columns {first} and {second}"
            ),
            Self::MissingHeader => f.write_str("a header row is required and the input is empty"),
            Self::UnknownColumn { name } => write!(f, "the header has no column named {name:?}"),
            Self::MissingField { line, column } => {
                write!(f, "line {line}: the record has no column {column}")
            }
            Self::InvalidField {
                line,
                column,
                header,
                expected,
                text,
            } => {
                write!(f, "line {line}, column {column}")?;
                if let Some(header) = header {
                    write!(f, " ({header})")?;
                }
                write!(f, ": {text:?} is not {expected}")
            }
            Self::TooManyFields { line, limit } => {
                write!(f, "line {line}: the record has more than {limit} fields")
            }
            Self::FieldTooLong {
                line,
                column,
                limit,
            } => write!(
                f,
                "line {line}, column {column}: the field is longer than {limit} bytes"
            ),
        }
    }
}

impl core::error::Error for CsvError {}
