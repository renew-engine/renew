//! The bytes on the wire: bounded line reading, JSON conversions, base64.

use std::io::BufRead;

use renew_json::tree::{Number, Tree};

/// The longest message accepted: 8 MiB. A longer line is skipped whole
/// and answered with a parse error.
pub const MAX_MESSAGE_BYTES: usize = 8 << 20;

/// One line read from the client.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// A complete line, without its newline.
    Text(Vec<u8>),
    /// A line longer than [`MAX_MESSAGE_BYTES`]; its bytes were discarded.
    TooLong,
    /// The input ended.
    End,
}

/// Read one newline-terminated line, never holding more than
/// [`MAX_MESSAGE_BYTES`] of it.
///
/// # Errors
///
/// An I/O error from the reader.
pub fn read_line(reader: &mut impl BufRead) -> std::io::Result<Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(if too_long {
                Line::TooLong
            } else if line.is_empty() {
                Line::End
            } else {
                Line::Text(line)
            });
        }
        let (chunk, done) = match buffer.iter().position(|&byte| byte == b'\n') {
            Some(at) => (&buffer[..at], Some(at + 1)),
            None => (buffer, None),
        };
        if !too_long {
            if line.len() + chunk.len() > MAX_MESSAGE_BYTES {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let consumed = done.unwrap_or(buffer.len());
        reader.consume(consumed);
        if done.is_some() {
            if too_long {
                return Ok(Line::TooLong);
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Line::Text(line));
        }
    }
}

/// The `renew` tool's JSON value as an owned tree.
#[must_use]
pub fn tree_of(value: &renew_cli::json::Value) -> Tree {
    use renew_cli::json::Value;
    match value {
        Value::Null => Tree::Null,
        Value::Bool(flag) => Tree::Bool(*flag),
        Value::Number(number) => Tree::Number(Number::Int(*number)),
        Value::Float(number) => {
            if number.is_finite() {
                Tree::Number(Number::Float(*number))
            } else {
                Tree::Null
            }
        }
        Value::String(text) => Tree::String(text.clone()),
        Value::Array(items) => Tree::Array(items.iter().map(tree_of).collect()),
        Value::Object(fields) => Tree::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), tree_of(value)))
                .collect(),
        ),
    }
}

/// An object from `(key, value)` pairs.
#[must_use]
pub fn object(fields: Vec<(&str, Tree)>) -> Tree {
    Tree::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

/// A string value.
#[must_use]
pub fn text(value: impl Into<String>) -> Tree {
    Tree::String(value.into())
}

/// Standard base64 with padding.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        let symbol = |shift: u32| char::from(ALPHABET[((triple >> shift) & 0x3f) as usize]);
        out.push(symbol(18));
        out.push(symbol(12));
        out.push(if chunk.len() > 1 { symbol(6) } else { '=' });
        out.push(if chunk.len() > 2 { symbol(0) } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }

    #[test]
    fn lines_are_split_and_bounded() {
        let data = b"one\r\ntwo\nthree";
        let mut reader = std::io::BufReader::with_capacity(2, &data[..]);
        assert_eq!(
            read_line(&mut reader).expect("io"),
            Line::Text(b"one".to_vec())
        );
        assert_eq!(
            read_line(&mut reader).expect("io"),
            Line::Text(b"two".to_vec())
        );
        assert_eq!(
            read_line(&mut reader).expect("io"),
            Line::Text(b"three".to_vec())
        );
        assert_eq!(read_line(&mut reader).expect("io"), Line::End);

        let mut long = vec![b'x'; MAX_MESSAGE_BYTES + 10];
        long.extend_from_slice(b"\nnext\n");
        let mut reader = std::io::BufReader::new(&long[..]);
        assert_eq!(read_line(&mut reader).expect("io"), Line::TooLong);
        assert_eq!(
            read_line(&mut reader).expect("io"),
            Line::Text(b"next".to_vec())
        );
    }

    #[test]
    fn a_long_line_with_no_newline_is_too_long_at_the_end_of_input() {
        let long = vec![b'y'; MAX_MESSAGE_BYTES + 20_000];
        let mut reader = std::io::BufReader::new(&long[..]);
        assert_eq!(read_line(&mut reader).expect("io"), Line::TooLong);
        assert_eq!(read_line(&mut reader).expect("io"), Line::End);
    }

    #[test]
    fn a_final_line_without_a_newline_is_still_a_line() {
        let mut reader = std::io::BufReader::new(&b"tail"[..]);
        assert_eq!(
            read_line(&mut reader).expect("io"),
            Line::Text(b"tail".to_vec())
        );
    }

    #[test]
    fn the_tools_values_become_json_trees() {
        use renew_cli::json::Value;
        let value = Value::Object(vec![
            ("null".to_string(), Value::Null),
            ("flag".to_string(), Value::Bool(true)),
            ("count".to_string(), Value::Number(-3)),
            ("ratio".to_string(), Value::Float(0.5)),
            ("nan".to_string(), Value::Float(f64::NAN)),
            ("name".to_string(), Value::String("x".to_string())),
            (
                "list".to_string(),
                Value::Array(vec![Value::Number(1), Value::Null]),
            ),
        ]);
        assert_eq!(
            tree_of(&value).to_compact(),
            r#"{"count":-3,"flag":true,"list":[1,null],"name":"x","nan":null,"null":null,"ratio":0.5}"#
        );
    }
}
