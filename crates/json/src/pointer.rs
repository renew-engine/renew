//! JSON Pointer (RFC 6901): naming one value inside a document.
//!
//! A pointer is either empty — the whole document — or a sequence of
//! `/token` steps. In a token `~1` stands for `/` and `~0` for `~`.
//! A step into an array is a decimal index with no leading zeros; the
//! `-` token (one past the end) names no existing value and finds
//! nothing.

use crate::{Kind, Value};
use std::borrow::Cow;

/// The steps of a pointer, unescaped.
///
/// `None` if the pointer is not empty and does not start with `/`,
/// which is the one way a pointer can be malformed.
#[must_use]
pub fn tokens(pointer: &str) -> Option<Tokens<'_>> {
    if pointer.is_empty() {
        return Some(Tokens { rest: None });
    }
    pointer
        .strip_prefix('/')
        .map(|rest| Tokens { rest: Some(rest) })
}

/// The unescaped steps of a JSON Pointer.
#[derive(Clone, Debug)]
pub struct Tokens<'a> {
    /// What follows the last consumed `/`, or `None` when done.
    rest: Option<&'a str>,
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Cow<'a, str>;

    fn next(&mut self) -> Option<Self::Item> {
        let rest = self.rest?;
        let (token, after) = match rest.split_once('/') {
            Some((token, after)) => (token, Some(after)),
            None => (rest, None),
        };
        self.rest = after;
        Some(unescape(token))
    }
}

/// One token with `~1` and `~0` resolved. A `~` followed by anything
/// else is kept as it is.
fn unescape(token: &str) -> Cow<'_, str> {
    if !token.contains('~') {
        return Cow::Borrowed(token);
    }
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '~' {
            match chars.peek() {
                Some('0') => {
                    chars.next();
                    out.push('~');
                }
                Some('1') => {
                    chars.next();
                    out.push('/');
                }
                _ => out.push('~'),
            }
        } else {
            out.push(character);
        }
    }
    Cow::Owned(out)
}

/// Append `name` to `out` as one pointer step: a `/`, then the name with
/// `~` and `/` escaped.
pub fn push_token(out: &mut String, name: &str) {
    out.push('/');
    for character in name.chars() {
        match character {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            other => out.push(other),
        }
    }
}

/// A token as an array index: decimal digits, no sign, no leading zeros.
#[must_use]
pub fn array_index(token: &str) -> Option<usize> {
    let well_formed = !token.is_empty()
        && token.bytes().all(|byte| byte.is_ascii_digit())
        && (token == "0" || !token.starts_with('0'));
    if well_formed {
        token.parse().ok()
    } else {
        None
    }
}

/// The value `pointer` names below `root`, if there is one.
///
/// ```
/// use renew_json::{Json, pointer};
///
/// let doc = Json::parse(br#"{"video": {"modes": [{"w": 1280}, {"w": 1920}]}}"#)?;
/// let width = pointer::lookup(doc.root(), "/video/modes/1/w");
/// assert_eq!(width.map(|v| v.as_u32()), Some(Ok(1920)));
/// assert!(pointer::lookup(doc.root(), "/video/modes/2").is_none());
/// # Ok::<(), renew_json::JsonError>(())
/// ```
#[must_use]
pub fn lookup<'a>(root: Value<'a>, pointer: &str) -> Option<Value<'a>> {
    let mut here = root;
    for token in tokens(pointer)? {
        here = match here.kind() {
            Kind::Object => here.get(&token)?,
            Kind::Array => here.index(array_index(&token)?)?,
            _ => return None,
        };
    }
    Some(here)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Json;

    #[test]
    fn the_examples_of_the_specification_resolve() {
        let doc = Json::parse(
            br#"{"foo": ["bar", "baz"], "": 0, "a/b": 1, "c%d": 2, "e^f": 3, "g|h": 4, "i\\j": 5, "k\"l": 6, " ": 7, "m~n": 8}"#,
        )
        .expect("the specification's document");
        let root = doc.root();
        let number = |pointer: &str| lookup(root, pointer).and_then(|value| value.as_u32().ok());
        assert_eq!(lookup(root, "").map(Value::at), Some(0));
        assert_eq!(lookup(root, "/foo").map(Value::len), Some(2));
        assert!(lookup(root, "/foo/0").is_some_and(|v| v.as_str().is_ok_and(|s| s == "bar")));
        assert_eq!(number("/"), Some(0));
        assert_eq!(number("/a~1b"), Some(1));
        assert_eq!(number("/c%d"), Some(2));
        assert_eq!(number("/e^f"), Some(3));
        assert_eq!(number("/g|h"), Some(4));
        assert_eq!(number("/i\\j"), Some(5));
        assert_eq!(number("/k\"l"), Some(6));
        assert_eq!(number("/ "), Some(7));
        assert_eq!(number("/m~0n"), Some(8));

        assert!(
            lookup(root, "foo").is_none(),
            "a pointer starts with a slash"
        );
        assert!(lookup(root, "/foo/-").is_none());
        assert!(lookup(root, "/foo/00").is_none());
        assert!(lookup(root, "/foo/2").is_none());
        assert!(lookup(root, "/foo/0/deeper").is_none());

        let mut built = String::new();
        push_token(&mut built, "a/b");
        push_token(&mut built, "m~n");
        assert_eq!(built, "/a~1b/m~0n");
    }
}
