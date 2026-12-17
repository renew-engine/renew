//! Cursor movement over the text itself: byte indices in, byte indices out,
//! always on a character boundary.

use core::ops::Range;

/// Marks that ride on the character before them; a cursor never stops
/// between a character and its marks.
pub(crate) fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}' | '\u{200D}' | '\u{E0100}'..='\u{E01EF}')
}

/// Moves `index` down to a character boundary inside `text`.
fn floor_boundary(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The cursor position one character after `index`.
///
/// A carriage return + line feed pair and a character with its combining
/// marks each count as one step.
#[must_use]
pub fn next_char(text: &str, index: usize) -> usize {
    let start = floor_boundary(text, index);
    let mut chars = text[start..].char_indices();
    let Some((_, first)) = chars.next() else {
        return text.len();
    };
    for (offset, c) in chars {
        if is_mark(c) || (first == '\r' && c == '\n' && offset == 1) {
            continue;
        }
        return start + offset;
    }
    text.len()
}

/// The cursor position one character before `index`.
#[must_use]
pub fn prev_char(text: &str, index: usize) -> usize {
    let end = floor_boundary(text, index);
    let mut chars = text[..end].char_indices().rev();
    let mut last = None;
    for (offset, c) in &mut chars {
        last = Some((offset, c));
        if !is_mark(c) {
            break;
        }
    }
    match last {
        Some((offset, '\n')) if text[..offset].ends_with('\r') => offset - 1,
        Some((offset, _)) => offset,
        None => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punctuation,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' || is_mark(c) {
        Class::Word
    } else {
        Class::Punctuation
    }
}

/// The cursor position at the start of the next word: past the rest of the
/// current word or punctuation run, then past the whitespace after it.
#[must_use]
pub fn next_word(text: &str, index: usize) -> usize {
    let start = floor_boundary(text, index);
    let mut chars = text[start..].char_indices().peekable();
    let Some(&(_, first)) = chars.peek() else {
        return text.len();
    };
    let kind = class(first);
    if kind != Class::Space {
        while chars.next_if(|&(_, c)| class(c) == kind).is_some() {}
    }
    while chars.next_if(|&(_, c)| class(c) == Class::Space).is_some() {}
    chars
        .peek()
        .map_or(text.len(), |&(offset, _)| start + offset)
}

/// The cursor position at the start of the word before `index`: back over
/// whitespace, then back over the word or punctuation run before it.
#[must_use]
pub fn prev_word(text: &str, index: usize) -> usize {
    let end = floor_boundary(text, index);
    let mut chars = text[..end].char_indices().rev().peekable();
    while chars.next_if(|&(_, c)| class(c) == Class::Space).is_some() {}
    let Some(&(mut at, first)) = chars.peek() else {
        return 0;
    };
    let kind = class(first);
    while let Some((offset, _)) = chars.next_if(|&(_, c)| class(c) == kind) {
        at = offset;
    }
    at
}

/// The word, whitespace run or punctuation run around `index`: what a
/// double-click selects.
#[must_use]
pub fn word_range(text: &str, index: usize) -> Range<usize> {
    let at = floor_boundary(text, index);
    let Some(kind) = text[at..]
        .chars()
        .next()
        .or_else(|| text[..at].chars().next_back())
        .map(class)
    else {
        return 0..0;
    };
    let at = if at == text.len() {
        prev_char(text, at)
    } else {
        at
    };
    let mut start = at;
    for (offset, c) in text[..at].char_indices().rev() {
        if class(c) != kind {
            break;
        }
        start = offset;
    }
    let mut end = at;
    for (offset, c) in text[at..].char_indices() {
        if class(c) != kind {
            break;
        }
        end = at + offset + c.len_utf8();
    }
    start..end
}
