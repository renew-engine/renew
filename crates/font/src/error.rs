//! The one error type of the crate.

use core::fmt;

/// Why a font file was refused, or why a glyph could not be produced.
///
/// Font files are untrusted input: every variant names a refusal, none of
/// them is a panic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FontError {
    /// The file ends before a structure it promises.
    Truncated,
    /// The first four bytes are not a TrueType, OpenType or collection signature.
    BadMagic,
    /// A table's offset or length points outside the file.
    BadOffset {
        /// The four-character tag of the table.
        table: [u8; 4],
    },
    /// A table every face must have is absent.
    MissingTable {
        /// The four-character tag of the table.
        table: [u8; 4],
    },
    /// A table is present but its contents contradict the format.
    BadTable {
        /// The four-character tag of the table.
        table: [u8; 4],
    },
    /// The file is valid but uses something this crate does not read.
    Unsupported {
        /// What was asked for.
        what: &'static str,
    },
    /// A collection was asked for a face index it does not contain.
    FaceIndexOutOfRange,
    /// A glyph index at or past the face's glyph count.
    GlyphOutOfRange,
    /// A glyph nests or repeats components past the decoder's fixed budget.
    TooComplex,
    /// A glyph's outline data contradicts the format.
    BadGlyph,
}

/// Renders a table tag for messages, replacing unprintable bytes.
fn tag_text(tag: [u8; 4]) -> [char; 4] {
    tag.map(|b| {
        if b.is_ascii_graphic() || b == b' ' {
            b as char
        } else {
            '?'
        }
    })
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tag = |f: &mut fmt::Formatter<'_>, lead: &str, table: [u8; 4], tail: &str| {
            let [a, b, c, d] = tag_text(table);
            write!(f, "{lead} '{a}{b}{c}{d}' {tail}")
        };
        match *self {
            Self::Truncated => f.write_str("the font file ends before a structure it promises"),
            Self::BadMagic => f.write_str("not a TrueType, OpenType or collection file"),
            Self::BadOffset { table } => tag(f, "table", table, "lies outside the file"),
            Self::MissingTable { table } => tag(f, "required table", table, "is absent"),
            Self::BadTable { table } => tag(f, "table", table, "contradicts the format"),
            Self::Unsupported { what } => write!(f, "unsupported: {what}"),
            Self::FaceIndexOutOfRange => f.write_str("the collection has no face at that index"),
            Self::GlyphOutOfRange => f.write_str("glyph index past the face's glyph count"),
            Self::TooComplex => f.write_str("glyph nests or repeats components past the budget"),
            Self::BadGlyph => f.write_str("glyph outline data contradicts the format"),
        }
    }
}

impl std::error::Error for FontError {}
