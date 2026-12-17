//! Pseudo-localisation: finding localisation bugs before a translator
//! exists.
//!
//! The source text is transformed so that it is still readable but
//! unmistakably not the original: letters gain accents (which shows up
//! fonts lacking glyphs and code that mangles non-ASCII text), the text
//! is lengthened (translations run a third longer than English on
//! average, and layouts sized for English clip), and the whole is
//! wrapped in brackets (a string shown without its closing bracket has
//! been truncated, and one shown without any brackets never went
//! through the string table at all).

/// How text is pseudo-localised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pseudo {
    /// Replace ASCII letters with accented look-alikes.
    pub accents: bool,
    /// Lengthen the text by about this many percent of its letter count
    /// (40 is typical).
    pub expand_percent: u8,
    /// Wrap the text in `[` and `]`.
    pub brackets: bool,
}

impl Default for Pseudo {
    /// Accents, 40 % expansion and brackets.
    fn default() -> Self {
        Self {
            accents: true,
            expand_percent: 40,
            brackets: true,
        }
    }
}

const LOWER: [char; 26] = [
    'á', 'ƀ', 'ç', 'ð', 'é', 'ƒ', 'ĝ', 'ĥ', 'î', 'ĵ', 'ķ', 'ļ', 'ɱ', 'ñ', 'ô', 'þ', 'ǫ', 'ŕ', 'š',
    'ţ', 'û', 'ṽ', 'ŵ', 'ẋ', 'ý', 'ž',
];
const UPPER: [char; 26] = [
    'Å', 'Ɓ', 'Ç', 'Ð', 'É', 'Ƒ', 'Ĝ', 'Ĥ', 'Î', 'Ĵ', 'Ķ', 'Ļ', 'Ṁ', 'Ñ', 'Ô', 'Þ', 'Ǫ', 'Ŕ', 'Š',
    'Ţ', 'Û', 'Ṽ', 'Ŵ', 'Ẋ', 'Ý', 'Ž',
];
/// What expansion pads with, cycled.
const FILLER: &str = "~ôñé ţŵô ţĥŕéé ƒôûŕ ƒîṽé šîẋ šéṽéñ éîĝĥţ ñîñé ţéñ";

/// The accented look-alike of an ASCII letter; any other character
/// unchanged.
#[must_use]
pub fn accented(character: char) -> char {
    let pick = |table: &[char; 26], base: char| {
        let offset = u32::from(character).wrapping_sub(u32::from(base));
        usize::try_from(offset)
            .ok()
            .and_then(|index| table.get(index))
            .copied()
            .unwrap_or(character)
    };
    match character {
        'a'..='z' => pick(&LOWER, 'a'),
        'A'..='Z' => pick(&UPPER, 'A'),
        other => other,
    }
}

/// Append `text` to `out` with its ASCII letters accented.
pub fn push_accented(text: &str, out: &mut String) {
    out.extend(text.chars().map(accented));
}

/// Apply the whole-message steps — expansion and the closing bracket —
/// to `out[start..]`, whose text has already been accented piece by
/// piece (and already has its opening bracket, if any).
pub(crate) fn finish(pseudo: Pseudo, start: usize, out: &mut String) {
    let letters = out
        .get(start..)
        .unwrap_or("")
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    let extra = letters * usize::from(pseudo.expand_percent) / 100;
    if extra > 0 {
        out.push(' ');
        out.extend(FILLER.chars().cycle().take(extra));
    }
    if pseudo.brackets {
        out.push(']');
    }
}

/// Append the pseudo-localised form of `text` to `out`.
///
/// For plain text. A message with arguments is pseudo-localised by
/// formatting it with a [`Pseudo`], which leaves the arguments alone.
pub fn pseudo_localize(text: &str, pseudo: Pseudo, out: &mut String) {
    let start = out.len();
    if pseudo.brackets {
        out.push('[');
    }
    if pseudo.accents {
        push_accented(text, out);
    } else {
        out.push_str(text);
    }
    finish(pseudo, start, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_gains_accents_length_and_brackets() {
        let mut out = String::new();
        pseudo_localize("Save Game", Pseudo::default(), &mut out);
        assert_eq!(out, "[Šáṽé Ĝáɱé ~ôñ]");
        assert!(out.chars().count() > "Save Game".chars().count() * 13 / 10);

        let mut plain = String::new();
        let quiet = Pseudo {
            accents: false,
            expand_percent: 0,
            brackets: false,
        };
        pseudo_localize("Save Game", quiet, &mut plain);
        assert_eq!(plain, "Save Game");
        // Every ASCII letter maps to a different non-ASCII one; nothing
        // else moves.
        for (index, character) in ('a'..='z').chain('A'..='Z').enumerate() {
            let mapped = accented(character);
            assert!(!mapped.is_ascii() && mapped.is_alphabetic(), "{index}");
        }
        assert_eq!(accented('7'), '7');
        assert_eq!(accented('ğ'), 'ğ');
    }
}
