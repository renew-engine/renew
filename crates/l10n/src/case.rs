//! Upper and lower case that respects the language.
//!
//! Unicode's default case mapping is right for most languages and wrong
//! for Turkish and Azerbaijani, where dotted and dotless i are two
//! separate letters: the capital of `i` is `İ` and the capital of `ı` is
//! `I`. Applying the default rules turns `istanbul` into `ISTANBUL`
//! (wrong: `İSTANBUL`) and `IŞIK` into `işik` (wrong: `ışık`), which is
//! the single most common localisation bug in interfaces that shout
//! their menu items in capitals.

use crate::locale::Locale;

const DOTTED_CAPITAL_I: char = '\u{130}';
const DOTLESS_SMALL_I: char = '\u{131}';
const COMBINING_DOT_ABOVE: char = '\u{307}';

/// Append `text` in upper case to `out`.
///
/// Full Unicode mapping (`ß` becomes `SS`); for Turkish and Azerbaijani
/// `i` becomes `İ` and `ı` becomes `I`.
pub fn to_upper(locale: &Locale, text: &str, out: &mut String) {
    let turkic = locale.has_dotless_i();
    for character in text.chars() {
        match character {
            'i' if turkic => out.push(DOTTED_CAPITAL_I),
            DOTLESS_SMALL_I => out.push('I'),
            other => out.extend(other.to_uppercase()),
        }
    }
}

/// Append `text` in lower case to `out`.
///
/// Full Unicode mapping, with a Greek capital sigma at the end of a word
/// becoming the final form `ς`; for Turkish and Azerbaijani `I` becomes
/// `ı` and `İ` becomes `i`.
pub fn to_lower(locale: &Locale, text: &str, out: &mut String) {
    let turkic = locale.has_dotless_i();
    let mut previous_is_letter = false;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            'I' if turkic => {
                // "I" followed by a combining dot is a decomposed "İ".
                if chars.peek() == Some(&COMBINING_DOT_ABOVE) {
                    chars.next();
                    out.push('i');
                } else {
                    out.push(DOTLESS_SMALL_I);
                }
            }
            DOTTED_CAPITAL_I if turkic => out.push('i'),
            'Σ' => {
                let next_is_letter = chars.peek().is_some_and(|next| next.is_alphabetic());
                out.push(if previous_is_letter && !next_is_letter {
                    'ς'
                } else {
                    'σ'
                });
            }
            other => out.extend(other.to_lowercase()),
        }
        previous_is_letter = character.is_alphabetic();
    }
}

/// Append `text` to `out` with its first letter in upper case and the
/// rest untouched, by the same language rules as [`to_upper`].
pub fn capitalize(locale: &Locale, text: &str, out: &mut String) {
    let mut chars = text.chars();
    if let Some(first) = chars.next() {
        let mut buffer = [0_u8; 4];
        to_upper(locale, first.encode_utf8(&mut buffer), out);
    }
    out.push_str(chars.as_str());
}

/// `text` in upper case, as a new string. See [`to_upper`].
#[must_use]
pub fn upper(locale: &Locale, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    to_upper(locale, text, &mut out);
    out
}

/// `text` in lower case, as a new string. See [`to_lower`].
#[must_use]
pub fn lower(locale: &Locale, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    to_lower(locale, text, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish_keeps_dotted_and_dotless_i_apart() {
        let tr = Locale::parse("tr-TR").unwrap();
        let en = Locale::EN;
        assert_eq!(upper(&tr, "istanbul ılık"), "İSTANBUL ILIK");
        assert_eq!(lower(&tr, "İSTANBUL ILIK"), "istanbul ılık");
        assert_eq!(upper(&tr, "çğöşü"), "ÇĞÖŞÜ");
        assert_eq!(lower(&tr, "I\u{307}ZMI\u{307}R"), "izmir", "a decomposed İ");
        // Lower then upper and back is the identity on Turkish text.
        let word = "Iğdır'ın İncisi";
        assert_eq!(lower(&tr, &upper(&tr, word)), lower(&tr, word));

        // The same text under the default rules.
        assert_eq!(upper(&en, "istanbul ılık"), "ISTANBUL ILIK");
        assert_eq!(lower(&en, "ISTANBUL"), "istanbul");
        assert_eq!(lower(&en, "İ"), "i\u{307}");
        assert_eq!(upper(&Locale::parse("az").unwrap(), "i"), "İ");

        let mut title = String::new();
        capitalize(&tr, "izmir'e git", &mut title);
        assert_eq!(title, "İzmir'e git");
        let mut empty = String::new();
        capitalize(&en, "", &mut empty);
        assert_eq!(empty, "");
    }

    #[test]
    fn default_mapping_is_full_unicode() {
        let de = Locale::parse("de").unwrap();
        assert_eq!(upper(&de, "straße"), "STRASSE");
        assert_eq!(lower(&de, "ÄÖÜ"), "äöü");
        let el = Locale::parse("el").unwrap();
        assert_eq!(lower(&el, "ΟΔΟΣ ΣΟΦΙΑΣ"), "οδος σοφιας");
        assert_eq!(upper(&Locale::EN, "ﬁre"), "FIRE");
        assert_eq!(lower(&Locale::parse("ru").unwrap(), "ПРИВЕТ"), "привет");
    }
}
