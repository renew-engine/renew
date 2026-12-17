//! Lists written the way a language writes them: "A, B and C".
//!
//! Joining items with commas in code and gluing "and" on from a string
//! table gets the separator, the conjunction and the comma before it
//! wrong in most languages. The patterns here follow CLDR.

use crate::locale::Locale;

/// Whether a list offers all of its items or a choice among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListStyle {
    /// "A, B and C".
    #[default]
    And,
    /// "A, B or C".
    Or,
}

/// The three joints of a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Joints {
    /// Between items that are not the last two.
    between: &'static str,
    /// Before the last of three or more.
    last: &'static str,
    /// Between the two items of a pair.
    pair: &'static str,
}

const fn joints(between: &'static str, last: &'static str, pair: &'static str) -> Joints {
    Joints {
        between,
        last,
        pair,
    }
}

fn joints_for(locale: &Locale, style: ListStyle) -> Joints {
    use ListStyle::{And, Or};
    // Most languages: commas, then the conjunction with no comma.
    let plain = |word: &'static str| joints(", ", word, word);
    match (locale.language(), style) {
        // American English keeps the comma before the conjunction; the
        // English of Britain, Canada, Australia and elsewhere drops it.
        ("en", And) if matches!(locale.region(), None | Some("US")) => {
            joints(", ", ", and ", " and ")
        }
        ("en", Or) if matches!(locale.region(), None | Some("US")) => joints(", ", ", or ", " or "),
        ("en", And) => plain(" and "),
        ("en", Or) => plain(" or "),
        ("tr", And) => plain(" ve "),
        ("tr", Or) => plain(" veya "),
        ("az", And) => plain(" və "),
        ("az", Or) => joints(", ", ", yaxud ", " yaxud "),
        ("de", And) => plain(" und "),
        ("de", Or) => plain(" oder "),
        ("fr", And) => plain(" et "),
        ("es", And) => plain(" y "),
        ("it" | "pt", And) => plain(" e "),
        ("es" | "it", Or) => plain(" o "),
        ("fr" | "pt", Or) => plain(" ou "),
        ("ru", And) => plain(" и "),
        ("ru", Or) => plain(" или "),
        ("uk", And) => plain(" і "),
        ("uk", Or) => plain(" або "),
        ("pl", And) => plain(" i "),
        ("pl", Or) => plain(" lub "),
        // Czech and Slovak tie the one-letter conjunction to the word
        // after it with a no-break space, so it never ends a line.
        ("cs", And) => plain(" a\u{a0}"),
        ("sk", And) => joints(", ", " a ", " a\u{a0}"),
        ("cs", Or) => plain(" nebo "),
        ("sk", Or) => plain(" alebo "),
        ("hu", And) => plain(" és "),
        ("hu", Or) => plain(" vagy "),
        ("el", And) => plain(" και "),
        ("el", Or) => plain(" ή "),
        ("ro", And) => plain(" și "),
        ("ro", Or) => plain(" sau "),
        ("fi", And) => plain(" ja "),
        ("fi", Or) => plain(" tai "),
        ("nl", And) => plain(" en "),
        ("nl", Or) => plain(" of "),
        ("sv", And) => plain(" och "),
        ("da" | "nb" | "nn" | "no", And) => plain(" og "),
        ("sv" | "da" | "nb" | "nn" | "no", Or) => plain(" eller "),
        ("ja", And) => joints("、", "、", "、"),
        ("ja", Or) => joints("、", "、または", "または"),
        ("ko", And) => plain(" 및 "),
        ("ko", Or) => plain(" 또는 "),
        ("zh", And) => joints("、", "和", "和"),
        ("zh", Or) => joints("、", "或", "或"),
        ("ar", And) => joints(" و", " و", " و"),
        ("ar", Or) => joints(" أو ", " أو ", " أو "),
        ("he" | "iw", And) => plain(" ו"),
        ("he" | "iw", Or) => plain(" או "),
        // A language not listed gets separators and no word it might
        // not have.
        _ => joints(", ", ", ", ", "),
    }
}

/// Spanish changes "y" to "e" before an *i* sound and "o" to "u" before
/// an *o* sound, so the two vowels do not run together.
fn spanish_conjunction(style: ListStyle, next: &str) -> &'static str {
    let mut letters = next.chars().flat_map(char::to_lowercase);
    let first = letters.next();
    let second = letters.next();
    let third = letters.next();
    match style {
        ListStyle::And => {
            let i_sound = matches!(first, Some('i' | 'í'))
                || (first == Some('h')
                    && matches!(second, Some('i' | 'í'))
                    && !matches!(third, Some('a' | 'e' | 'o')));
            if i_sound { " e " } else { " y " }
        }
        ListStyle::Or => {
            let o_sound = matches!(first, Some('o' | 'ó' | '8'))
                || (first == Some('h') && matches!(second, Some('o' | 'ó')))
                || (first == Some('1')
                    && second == Some('1')
                    && !third.is_some_and(|c| c.is_ascii_digit()));
            if o_sound { " u " } else { " o " }
        }
    }
}

/// Append `items` to `out` as a list in `locale`'s style.
///
/// One item is written alone and no items write nothing.
pub fn format_list<S: AsRef<str>>(
    locale: &Locale,
    items: &[S],
    style: ListStyle,
    out: &mut String,
) {
    let joints = joints_for(locale, style);
    let spanish = locale.language() == "es";
    let count = items.len();
    for (index, item) in items.iter().enumerate() {
        let item = item.as_ref();
        if index > 0 {
            let is_last = index + 1 == count;
            let joint = match (is_last, count) {
                (true, 2) => joints.pair,
                (true, _) => joints.last,
                (false, _) => joints.between,
            };
            out.push_str(if spanish && is_last {
                spanish_conjunction(style, item)
            } else {
                joint
            });
        }
        out.push_str(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(tag: &str, items: &[&str], style: ListStyle) -> String {
        let mut out = String::new();
        format_list(
            &Locale::parse(tag).expect("a valid tag"),
            items,
            style,
            &mut out,
        );
        out
    }

    #[test]
    fn lists_use_each_languages_separators_and_conjunction() {
        let three = ["A", "B", "C"];
        assert_eq!(list("en", &[], ListStyle::And), "");
        assert_eq!(list("en", &["A"], ListStyle::And), "A");
        assert_eq!(list("en", &["A", "B"], ListStyle::And), "A and B");
        assert_eq!(list("en", &three, ListStyle::And), "A, B, and C");
        assert_eq!(list("en-US", &three, ListStyle::And), "A, B, and C");
        assert_eq!(list("en-GB", &three, ListStyle::And), "A, B and C");
        assert_eq!(list("en-CA", &three, ListStyle::Or), "A, B or C");
        assert_eq!(list("en", &three, ListStyle::Or), "A, B, or C");
        assert_eq!(
            list("en", &["A", "B", "C", "D"], ListStyle::And),
            "A, B, C, and D"
        );
        assert_eq!(list("tr", &three, ListStyle::And), "A, B ve C");
        assert_eq!(list("tr", &["A", "B"], ListStyle::Or), "A veya B");
        assert_eq!(list("de", &three, ListStyle::And), "A, B und C");
        assert_eq!(list("fr", &three, ListStyle::Or), "A, B ou C");
        assert_eq!(list("it", &three, ListStyle::And), "A, B e C");
        assert_eq!(list("pt-BR", &three, ListStyle::Or), "A, B ou C");
        assert_eq!(list("ru", &three, ListStyle::And), "A, B и C");
        assert_eq!(list("pl", &three, ListStyle::Or), "A, B lub C");
        assert_eq!(list("ja", &three, ListStyle::And), "A、B、C");
        assert_eq!(list("ja", &three, ListStyle::Or), "A、B、またはC");
        assert_eq!(list("ko", &three, ListStyle::And), "A, B 및 C");
        assert_eq!(list("zh", &three, ListStyle::And), "A、B和C");
        assert_eq!(list("ar", &three, ListStyle::And), "A وB وC");
        assert_eq!(list("ar", &three, ListStyle::Or), "A أو B أو C");
        assert_eq!(list("ko", &three, ListStyle::Or), "A, B 또는 C");
        assert_eq!(list("zh", &["A", "B"], ListStyle::Or), "A或B");
        assert_eq!(list("es", &three, ListStyle::And), "A, B y C");
        assert_eq!(list("pt", &three, ListStyle::And), "A, B e C");
        assert_eq!(list("ru", &three, ListStyle::Or), "A, B или C");
        assert_eq!(list("pl", &three, ListStyle::And), "A, B i C");
        assert_eq!(list("de", &three, ListStyle::Or), "A, B oder C");
        assert_eq!(list("cs", &three, ListStyle::And), "A, B a\u{a0}C");
        assert_eq!(list("az", &three, ListStyle::Or), "A, B, yaxud C");
        assert_eq!(list("xx", &three, ListStyle::And), "A, B, C");
    }

    #[test]
    fn spanish_avoids_doubling_a_vowel_sound() {
        assert_eq!(list("es", &["pan", "vino"], ListStyle::And), "pan y vino");
        assert_eq!(
            list("es", &["padre", "hijo"], ListStyle::And),
            "padre e hijo"
        );
        assert_eq!(
            list("es", &["Ana", "Luis", "Inés"], ListStyle::And),
            "Ana, Luis e Inés"
        );
        assert_eq!(
            list("es", &["agua", "hielo"], ListStyle::And),
            "agua y hielo"
        );
        assert_eq!(
            list("es", &["siete", "ocho"], ListStyle::Or),
            "siete u ocho"
        );
        assert_eq!(
            list("es", &["mujer", "hombre"], ListStyle::Or),
            "mujer u hombre"
        );
        assert_eq!(list("es", &["10", "11"], ListStyle::Or), "10 u 11");
        assert_eq!(list("es", &["rojo", "azul"], ListStyle::Or), "rojo o azul");
    }
}
