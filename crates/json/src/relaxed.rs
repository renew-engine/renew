//! Hand-written JSON: comments and trailing commas.
//!
//! Files people edit by hand — settings, tuning tables — are kinder with
//! `//` and `/* */` comments and with a comma allowed after the last
//! element. [`to_strict`] turns such text into strict JSON **of exactly
//! the same length**: every comment character and every trailing comma
//! becomes a space, and line breaks inside comments stay line breaks. So
//! every offset, line and column the strict reader then reports is true
//! of the file the person is looking at.
//!
//! ```
//! use renew_json::{Json, relaxed};
//!
//! let text = br#"{
//!   // window size
//!   "width": 1280, /* pixels */
//!   "modes": [1, 2, 3,],
//! }"#;
//! let strict = relaxed::to_strict(text)?;
//! let doc = Json::parse(&strict)?;
//! assert_eq!(doc.root().get("width").map(|v| v.as_u32()), Some(Ok(1280)));
//! # Ok::<(), renew_json::relaxed::RelaxedError>(())
//! ```
//!
//! Nothing else is relaxed: names still need quotes, strings still use
//! double quotes, numbers are still JSON numbers.

use crate::JsonError;
use core::fmt;

/// Why relaxed text was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelaxedError {
    /// A `/*` comment is never closed.
    UnterminatedComment {
        /// Byte offset of the comment's `/*`.
        at: usize,
    },
    /// The text, with comments and trailing commas removed, is not JSON.
    Json(JsonError),
}

impl fmt::Display for RelaxedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnterminatedComment { at } => {
                write!(f, "the comment opened at byte {at} is never closed")
            }
            Self::Json(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for RelaxedError {}

impl From<JsonError> for RelaxedError {
    fn from(error: JsonError) -> Self {
        Self::Json(error)
    }
}

/// Blank out `bytes[from..to]`, keeping line breaks.
fn blank(bytes: &mut [u8], from: usize, to: usize) {
    for byte in bytes.get_mut(from..to).unwrap_or(&mut []) {
        if *byte != b'\n' && *byte != b'\r' {
            *byte = b' ';
        }
    }
}

/// Strict JSON of the same length as `bytes`: comments, trailing commas
/// and a leading byte-order mark become spaces.
///
/// # Errors
///
/// [`RelaxedError::UnterminatedComment`]. Everything else that may be
/// wrong with the text is left for the strict reader to name.
pub fn to_strict(bytes: &[u8]) -> Result<Vec<u8>, RelaxedError> {
    let mut out = bytes.to_vec();
    let mut at = 0;
    if bytes.starts_with(b"\xEF\xBB\xBF") {
        blank(&mut out, 0, 3);
        at = 3;
    }
    // The last comma seen with nothing but whitespace and comments
    // after it so far.
    let mut pending_comma: Option<usize> = None;
    // Whether the last significant token was a complete value, which is
    // the only thing a forgivable comma can follow: `[1,]` is relaxed,
    // `[,]` and `[1,,]` are simply wrong.
    let mut after_value = false;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => {
                pending_comma = None;
                after_value = true;
                // Skip the string; an escape protects the next byte.
                at += 1;
                while let Some(&inner) = bytes.get(at) {
                    at += 1;
                    match inner {
                        b'\\' => at += 1,
                        b'"' => break,
                        _ => {}
                    }
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let end = bytes
                    .get(at..)
                    .and_then(|rest| rest.iter().position(|&b| b == b'\n' || b == b'\r'))
                    .map_or(bytes.len(), |len| at + len);
                blank(&mut out, at, end);
                at = end;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let body = bytes.get(at + 2..).unwrap_or(&[]);
                let Some(close) = body.windows(2).position(|pair| pair == b"*/") else {
                    return Err(RelaxedError::UnterminatedComment { at });
                };
                let end = at + 2 + close + 2;
                blank(&mut out, at, end);
                at = end;
            }
            b',' => {
                pending_comma = after_value.then_some(at);
                after_value = false;
                at += 1;
            }
            b']' | b'}' => {
                if let Some(comma) = pending_comma.take() {
                    blank(&mut out, comma, comma + 1);
                }
                after_value = true;
                at += 1;
            }
            b' ' | b'\t' | b'\n' | b'\r' => at += 1,
            _ => {
                pending_comma = None;
                // An opening bracket or a colon is not a value; anything
                // else here is part of a number or a literal.
                after_value = !matches!(byte, b'[' | b'{' | b':');
                at += 1;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Json, JsonErrorKind};

    /// Text assembled at random from JSON's own pieces and comment
    /// markers: the rewrite never panics, never changes the length, and
    /// never touches a document that was already strict JSON.
    #[test]
    fn arbitrary_text_keeps_its_length_and_strict_documents_are_left_alone() {
        const PIECES: [&str; 20] = [
            "{", "}", "[", "]", ",", ":", "\"", "\\", "//", "/*", "*/", "\n", " ", "1", "-2.5e3",
            "true", "null", "\"k\"", "\"a,]\"", "é",
        ];
        let mut state = 0x0123_4567_89AB_CDEF_u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % 4096).unwrap() % bound
        };
        let mut strict_documents = 0;
        for _ in 0..20_000 {
            let text: String = (0..next(12)).map(|_| PIECES[next(PIECES.len())]).collect();
            let already_strict = Json::parse(text.as_bytes()).is_ok();
            let result = to_strict(text.as_bytes());
            // Only an unclosed comment is refused: the rewrite does not parse.
            if let Err(error) = &result {
                assert!(
                    matches!(error, RelaxedError::UnterminatedComment { at }
                        if !already_strict && *at < text.len()),
                    "{text:?}"
                );
                continue;
            }
            let rewritten = result.unwrap();
            assert_eq!(rewritten.len(), text.len(), "{text:?}");
            if already_strict {
                strict_documents += 1;
                assert_eq!(rewritten, text.as_bytes(), "{text:?}");
            }
            // Whatever the reader makes of it, it makes without panicking.
            let _ = Json::parse(&rewritten);
        }
        assert!(
            strict_documents > 100,
            "the generator should produce valid documents"
        );
    }

    #[test]
    fn comments_and_trailing_commas_become_spaces_of_the_same_length() {
        let text = "\u{FEFF}{ // one\n  \"a\": [1, 2, /* two\n lines */ ], \"b\": \"// not, a comment,]\" ,\n}";
        let strict = to_strict(text.as_bytes()).expect("well-formed comments");
        assert_eq!(strict.len(), text.len());
        let doc = Json::parse(&strict).expect("strict JSON");
        assert_eq!(doc.root().get("a").map(crate::Value::len), Some(2));
        assert!(
            doc.root()
                .get("b")
                .is_some_and(|b| b.as_str().is_ok_and(|s| s == "// not, a comment,]"))
        );
        // Line structure is untouched, so a later refusal points at the
        // right line of the original file.
        let line_ends =
            |bytes: &[u8]| -> usize { bytes.iter().map(|&b| usize::from(b == b'\n')).sum() };
        assert_eq!(line_ends(&strict), line_ends(text.as_bytes()));

        assert_eq!(
            to_strict(b"[1, /* never closed"),
            Err(RelaxedError::UnterminatedComment { at: 4 })
        );
        // Only a comma directly before a closing bracket is forgiven.
        for wrong in [
            &b"[1,,]"[..],
            b"[,]",
            b"{,}",
            b"[1, /* gap */ ,]",
            b"{\"a\":,}",
        ] {
            let strict = to_strict(wrong).expect("no unterminated comment");
            assert!(Json::parse(&strict).is_err(), "{wrong:?}");
        }
        for fine in [
            &b"[1,]"[..],
            b"[[1,],]",
            b"{\"a\":{\"b\":null,},}",
            b"[\"x\" , // c\n]",
        ] {
            let strict = to_strict(fine).expect("no unterminated comment");
            assert!(Json::parse(&strict).is_ok(), "{fine:?}");
        }
        let broken = "{\n  \"a\": 1, // fine\n  \"b\": tru\n}";
        let strict = to_strict(broken.as_bytes()).expect("comments are fine");
        let error = Json::parse(&strict).expect_err("a misspelled literal");
        assert_eq!(error.line_and_column(broken.as_bytes()).0, 3);
        assert!(!matches!(error.kind(), JsonErrorKind::Empty));
    }
}
