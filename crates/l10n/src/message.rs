//! Message patterns: text with arguments, plurals and selections.
//!
//! The syntax is the widely used ICU `MessageFormat` subset:
//!
//! ```text
//! Hello, {name}!                                   an argument by name
//! {0} of {1}                                       arguments by position
//! Score: {points, number}                          a number, grouped for the locale
//! {ratio, number, percent}                         0.5 as 50%
//! {n, number, integer}                             rounded to a whole number
//! {score, number, compact}                         1234567 as 1.2M (an extension)
//! {count, plural, =0 {No items} one {# item} other {# items}}
//! {place, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}
//! {gender, select, female {She} male {He} other {They}} left.
//! ```
//!
//! In a plural, `=N` matches the number exactly and takes precedence
//! over the category keywords; `#` stands for the number; `offset:N`
//! subtracts `N` before the category is chosen and before `#` is shown.
//! An apostrophe quotes syntax characters: `'{'` is a literal brace and
//! `''` is one apostrophe; an apostrophe before anything else is just an
//! apostrophe.
//!
//! A pattern is parsed once into a [`Message`]; formatting walks the
//! parsed form and appends to a caller's `String`.

use crate::error::L10nError;
use crate::locale::Locale;
use crate::number::{format_compact_number, format_decimal, format_number, format_percent};
use crate::plural::{Number, PluralCategory, ordinal_category, plural_category};
use crate::pseudo::{self, Pseudo};
use core::fmt::Write as _;

/// How deeply plural and select arms may nest.
const MAX_NESTING: usize = 8;

/// One argument handed to a message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arg<'a> {
    /// Text, inserted as it is.
    Text(&'a str),
    /// A whole number.
    Int(i64),
    /// A number that may have a fraction.
    Float(f64),
}

impl<'a> From<&'a str> for Arg<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

impl<'a> From<&'a String> for Arg<'a> {
    fn from(value: &'a String) -> Self {
        Self::Text(value)
    }
}

macro_rules! arg_from_ints {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Arg<'_> {
            fn from(value: $kind) -> Self {
                match Number::from(value) {
                    Number::Int(whole) => Self::Int(whole),
                    Number::Float(float) => Self::Float(float),
                }
            }
        }
    )*};
}

arg_from_ints!(i8, i16, i32, i64, u8, u16, u32, u64, usize, f32, f64);

impl Arg<'_> {
    /// The argument as a number, if it is one or spells one.
    fn number(self) -> Option<Number> {
        match self {
            Self::Int(value) => Some(Number::Int(value)),
            Self::Float(value) => Some(Number::Float(value)),
            Self::Text(text) => {
                let text = text.trim();
                text.parse::<i64>().map(Number::Int).ok().or_else(|| {
                    text.parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                        .map(Number::Float)
                })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumberStyle {
    Default,
    Integer,
    Percent,
    Compact,
}

#[derive(Clone, Debug, PartialEq)]
struct PluralArms {
    /// `=N` arms, in pattern order.
    exact: Vec<(i64, Vec<Part>)>,
    /// One slot per category, indexed by [`PluralCategory::index`].
    by_category: [Option<Vec<Part>>; 6],
}

#[derive(Clone, Debug, PartialEq)]
enum Part {
    Text(String),
    /// `{name}`
    Arg(String),
    /// `{name, number[, style]}`
    Number(String, NumberStyle),
    /// `#` inside a plural arm.
    Pound,
    Plural {
        name: String,
        ordinal: bool,
        offset: i64,
        arms: Box<PluralArms>,
    },
    Select {
        name: String,
        arms: Vec<(String, Vec<Part>)>,
    },
}

/// A parsed message pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    source: String,
    parts: Vec<Part>,
}

fn invalid(at: usize, reason: &'static str) -> L10nError {
    L10nError::InvalidMessage { at, reason }
}

struct Parser<'p> {
    source: &'p str,
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.source
            .get(self.at..)
            .and_then(|rest| rest.chars().next())
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.at += character.len_utf8();
        Some(character)
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    fn expect(&mut self, wanted: char, reason: &'static str) -> Result<(), L10nError> {
        if self.peek() == Some(wanted) {
            self.bump();
            Ok(())
        } else {
            Err(invalid(self.at, reason))
        }
    }

    /// A run of characters that are neither syntax nor whitespace.
    fn word(&mut self) -> &str {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|c| !c.is_whitespace() && !matches!(c, '{' | '}' | ',' | '#' | '\''))
        {
            self.bump();
        }
        self.source.get(start..self.at).unwrap_or("")
    }

    /// Message text up to a closing brace (when nested) or the end.
    fn parts(&mut self, depth: usize, in_plural: bool) -> Result<Vec<Part>, L10nError> {
        let mut parts = Vec::new();
        let mut text = String::new();
        let flush = |text: &mut String, parts: &mut Vec<Part>| {
            if !text.is_empty() {
                parts.push(Part::Text(core::mem::take(text)));
            }
        };
        loop {
            match self.peek() {
                None => {
                    if depth > 0 {
                        return Err(invalid(self.at, "a '{' is never closed"));
                    }
                    break;
                }
                Some('}') => {
                    if depth == 0 {
                        return Err(invalid(self.at, "a '}' with no '{' before it"));
                    }
                    break;
                }
                Some('{') => {
                    flush(&mut text, &mut parts);
                    self.bump();
                    parts.push(self.argument(depth)?);
                }
                Some('#') if in_plural => {
                    flush(&mut text, &mut parts);
                    self.bump();
                    parts.push(Part::Pound);
                }
                Some('\'') => {
                    self.bump();
                    self.quoted(&mut text, in_plural);
                }
                Some(other) => {
                    self.bump();
                    text.push(other);
                }
            }
        }
        flush(&mut text, &mut parts);
        Ok(parts)
    }

    /// What follows an apostrophe: a doubled apostrophe, a quoted run of
    /// syntax, or nothing special.
    fn quoted(&mut self, text: &mut String, in_plural: bool) {
        match self.peek() {
            Some('\'') => {
                self.bump();
                text.push('\'');
            }
            Some(next) if matches!(next, '{' | '}') || (in_plural && next == '#') => {
                // Quoted until the next lone apostrophe (or the end).
                while let Some(character) = self.bump() {
                    if character == '\'' {
                        if self.peek() == Some('\'') {
                            self.bump();
                            text.push('\'');
                        } else {
                            break;
                        }
                    } else {
                        text.push(character);
                    }
                }
            }
            _ => text.push('\''),
        }
    }

    /// Everything after an opening brace, through its closing brace.
    fn argument(&mut self, depth: usize) -> Result<Part, L10nError> {
        if depth >= MAX_NESTING {
            return Err(invalid(self.at, "arguments are nested too deeply"));
        }
        self.skip_whitespace();
        let name_at = self.at;
        let name = self.word().to_owned();
        if name.is_empty() {
            return Err(invalid(name_at, "an argument has no name"));
        }
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Part::Arg(name));
        }
        self.expect(',', "expected ',' or '}' after the argument name")?;
        self.skip_whitespace();
        let kind_at = self.at;
        let kind = self.word().to_owned();
        self.skip_whitespace();
        let part = match kind.as_str() {
            "number" => {
                let mut style = NumberStyle::Default;
                if self.peek() == Some(',') {
                    self.bump();
                    self.skip_whitespace();
                    let style_at = self.at;
                    style = match self.word() {
                        "integer" => NumberStyle::Integer,
                        "percent" => NumberStyle::Percent,
                        "compact" => NumberStyle::Compact,
                        _ => return Err(invalid(style_at, "an unknown number style")),
                    };
                    self.skip_whitespace();
                }
                Part::Number(name, style)
            }
            "plural" | "selectordinal" => {
                self.expect(',', "expected ',' before the plural forms")?;
                self.plural(name, kind == "selectordinal", depth)?
            }
            "select" => {
                self.expect(',', "expected ',' before the choices")?;
                self.select(name, depth)?
            }
            _ => return Err(invalid(kind_at, "an unknown argument type")),
        };
        self.expect('}', "expected '}' to close the argument")?;
        Ok(part)
    }

    /// One `{ ... }` arm body.
    fn arm(&mut self, depth: usize, in_plural: bool) -> Result<Vec<Part>, L10nError> {
        self.skip_whitespace();
        self.expect('{', "expected '{' to open a form")?;
        let parts = self.parts(depth + 1, in_plural)?;
        self.expect('}', "expected '}' to close a form")?;
        Ok(parts)
    }

    fn plural(&mut self, name: String, ordinal: bool, depth: usize) -> Result<Part, L10nError> {
        let mut arms = PluralArms {
            exact: Vec::new(),
            by_category: [const { None }; 6],
        };
        let mut offset = 0_i64;
        self.skip_whitespace();
        if self
            .source
            .get(self.at..)
            .is_some_and(|rest| rest.starts_with("offset:"))
        {
            self.at += "offset:".len();
            self.skip_whitespace();
            let at = self.at;
            offset = self
                .word()
                .parse()
                .map_err(|_| invalid(at, "the plural offset is not a whole number"))?;
        }
        loop {
            self.skip_whitespace();
            let at = self.at;
            if self.peek() == Some('}') {
                break;
            }
            let selector = self.word().to_owned();
            if let Some(exact) = selector.strip_prefix('=') {
                let value = exact.parse().map_err(|_| {
                    invalid(at, "an exact plural form needs a whole number after '='")
                })?;
                let body = self.arm(depth, true)?;
                arms.exact.push((value, body));
            } else {
                let category = PluralCategory::from_keyword(&selector)
                    .ok_or_else(|| invalid(at, "an unknown plural category"))?;
                let body = self.arm(depth, true)?;
                arms.by_category
                    .get_mut(category.index())
                    .map_or(Ok(()), |slot| {
                        if slot.is_some() {
                            return Err(invalid(at, "a plural category is given twice"));
                        }
                        *slot = Some(body);
                        Ok(())
                    })?;
            }
        }
        if arms
            .by_category
            .get(PluralCategory::Other.index())
            .is_none_or(Option::is_none)
        {
            return Err(invalid(self.at, "a plural needs an 'other' form"));
        }
        Ok(Part::Plural {
            name,
            ordinal,
            offset,
            arms: Box::new(arms),
        })
    }

    fn select(&mut self, name: String, depth: usize) -> Result<Part, L10nError> {
        let mut arms: Vec<(String, Vec<Part>)> = Vec::new();
        loop {
            self.skip_whitespace();
            let at = self.at;
            if self.peek() == Some('}') {
                break;
            }
            let keyword = self.word().to_owned();
            if keyword.is_empty() {
                return Err(invalid(at, "a choice has no keyword"));
            }
            if arms.iter().any(|(existing, _)| *existing == keyword) {
                return Err(invalid(at, "a choice is given twice"));
            }
            let body = self.arm(depth, false)?;
            arms.push((keyword, body));
        }
        if !arms.iter().any(|(keyword, _)| keyword == "other") {
            return Err(invalid(self.at, "a select needs an 'other' choice"));
        }
        Ok(Part::Select { name, arms })
    }
}

/// Everything a formatting pass needs to know.
struct Context<'c, 'a> {
    /// Writes the numbers.
    locale: &'c Locale,
    /// The language the pattern is written in: chooses plural and
    /// ordinal forms.
    language: &'c Locale,
    args: &'c [(&'c str, Arg<'a>)],
    pseudo: Option<Pseudo>,
}

impl Context<'_, '_> {
    /// The argument called `name`: by name first, then — for a name that
    /// is a number — by position.
    fn arg(&self, name: &str) -> Option<Arg<'_>> {
        self.args
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
            .or_else(|| {
                let position: usize = name.parse().ok()?;
                self.args.get(position).map(|(_, value)| *value)
            })
    }

    fn text(&self, text: &str, out: &mut String) {
        match self.pseudo {
            Some(pseudo) if pseudo.accents => pseudo::push_accented(text, out),
            _ => out.push_str(text),
        }
    }

    /// An argument the caller did not supply is shown as its own
    /// placeholder, so the gap is visible on screen instead of silent.
    fn missing(name: &str, out: &mut String) {
        out.push('{');
        out.push_str(name);
        out.push('}');
    }

    fn format(&self, parts: &[Part], pound: Option<Number>, out: &mut String) {
        for part in parts {
            match part {
                Part::Text(text) => self.text(text, out),
                Part::Pound => match pound {
                    Some(number) => format_number(self.locale, number, out),
                    None => out.push('#'),
                },
                Part::Arg(name) => match self.arg(name) {
                    Some(Arg::Text(text)) => out.push_str(text),
                    Some(Arg::Int(value)) => format_number(self.locale, Number::Int(value), out),
                    Some(Arg::Float(value)) => {
                        format_number(self.locale, Number::Float(value), out);
                    }
                    None => Self::missing(name, out),
                },
                Part::Number(name, style) => match self.arg(name).map(|arg| (arg, arg.number())) {
                    Some((_, Some(number))) => self.number(number, *style, out),
                    Some((Arg::Text(text), None)) => out.push_str(text),
                    _ => Self::missing(name, out),
                },
                Part::Plural {
                    name,
                    ordinal,
                    offset,
                    arms,
                } => self.plural(name, *ordinal, *offset, arms, out),
                Part::Select { name, arms } => self.select(name, arms, pound, out),
            }
        }
    }

    fn number(&self, number: Number, style: NumberStyle, out: &mut String) {
        let as_float = match number {
            // Exact for every integer a message would show.
            #[expect(clippy::cast_precision_loss, reason = "nearest double is the intent")]
            Number::Int(value) => value as f64,
            Number::Float(value) => value,
        };
        match style {
            NumberStyle::Default => format_number(self.locale, number, out),
            NumberStyle::Integer => match number {
                Number::Int(_) => format_number(self.locale, number, out),
                Number::Float(value) => format_decimal(self.locale, value, 0, 0, out),
            },
            NumberStyle::Percent => format_percent(self.locale, as_float, 0, out),
            NumberStyle::Compact => format_compact_number(self.locale, number, out),
        }
    }

    fn plural(&self, name: &str, ordinal: bool, offset: i64, arms: &PluralArms, out: &mut String) {
        let other = arms
            .by_category
            .get(PluralCategory::Other.index())
            .and_then(Option::as_deref)
            .unwrap_or(&[]);
        let Some(number) = self.arg(name).and_then(Arg::number) else {
            // Not a number (or not supplied): the general form, with the
            // placeholder standing where the number would.
            self.format(other, None, out);
            return;
        };
        // Exact forms compare against the number as given.
        let exact = arms.exact.iter().find(|(value, _)| match number {
            Number::Int(given) => given == *value,
            #[expect(
                clippy::cast_precision_loss,
                reason = "comparison with a small literal"
            )]
            #[expect(clippy::float_cmp, reason = "an exact form matches an exact value")]
            Number::Float(given) => given == *value as f64,
        });
        let shown = match number {
            Number::Int(given) => Number::Int(given.saturating_sub(offset)),
            #[expect(clippy::cast_precision_loss, reason = "offsets are small")]
            Number::Float(given) => Number::Float(given - offset as f64),
        };
        if let Some((_, body)) = exact {
            self.format(body, Some(shown), out);
            return;
        }
        let category = if ordinal {
            match shown {
                Number::Int(value) => ordinal_category(self.language, value.unsigned_abs()),
                Number::Float(_) => PluralCategory::Other,
            }
        } else {
            plural_category(self.language, shown)
        };
        let body = arms
            .by_category
            .get(category.index())
            .and_then(Option::as_deref)
            .unwrap_or(other);
        self.format(body, Some(shown), out);
    }

    fn select(
        &self,
        name: &str,
        arms: &[(String, Vec<Part>)],
        pound: Option<Number>,
        out: &mut String,
    ) {
        let mut spelled = String::new();
        let key: &str = match self.arg(name) {
            Some(Arg::Text(text)) => text,
            Some(Arg::Int(value)) => {
                let _ = write!(spelled, "{value}");
                &spelled
            }
            Some(Arg::Float(value)) => {
                let _ = write!(spelled, "{value}");
                &spelled
            }
            None => "other",
        };
        let body = arms
            .iter()
            .find(|(keyword, _)| keyword == key)
            .or_else(|| arms.iter().find(|(keyword, _)| keyword == "other"))
            .map_or(&[][..], |(_, body)| body.as_slice());
        self.format(body, pound, out);
    }
}

impl Message {
    /// Parse a pattern.
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidMessage`] with the byte offset and a reason:
    /// an unclosed brace, an unknown argument type, a plural or select
    /// without an `other` form, and so on.
    pub fn parse(pattern: &str) -> Result<Self, L10nError> {
        let mut parser = Parser {
            source: pattern,
            at: 0,
        };
        let parts = parser.parts(0, false)?;
        Ok(Self {
            source: pattern.to_owned(),
            parts,
        })
    }

    /// A message that is `text` verbatim, with nothing in it treated as
    /// syntax.
    #[must_use]
    pub fn literal(text: &str) -> Self {
        Self {
            source: text.to_owned(),
            parts: if text.is_empty() {
                Vec::new()
            } else {
                vec![Part::Text(text.to_owned())]
            },
        }
    }

    /// The pattern as it was written.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The message's text, if it has no arguments at all (quoting
    /// already resolved).
    #[must_use]
    pub fn plain_text(&self) -> Option<&str> {
        match self.parts.as_slice() {
            [] => Some(""),
            [Part::Text(text)] => Some(text),
            _ => None,
        }
    }

    /// Append the message, formatted for `locale` with `args`, to `out`.
    ///
    /// Arguments are looked up by name; a placeholder whose name is a
    /// number (`{0}`) falls back to the argument at that position.
    /// Numbers are written with the locale's separators — pass a number
    /// as [`Arg::Text`] to show it digit for digit (a year, an
    /// identifier). A placeholder with no argument is written back as
    /// `{name}` so the omission shows.
    pub fn format(&self, locale: &Locale, args: &[(&str, Arg<'_>)], out: &mut String) {
        self.format_with(locale, args, None, out);
    }

    /// [`format`](Self::format), optionally pseudo-localised: the
    /// message's own text is transformed and the arguments are not.
    pub fn format_with(
        &self,
        locale: &Locale,
        args: &[(&str, Arg<'_>)],
        pseudo: Option<Pseudo>,
        out: &mut String,
    ) {
        self.format_in(locale, locale, args, pseudo, out);
    }

    /// [`format_with`](Self::format_with) for a pattern written in
    /// `language` and shown to a player using `locale`: plural and
    /// ordinal forms are chosen by `language`'s rules (the forms in the
    /// pattern are that language's), numbers are written with `locale`'s
    /// separators (the player's way of reading them). This is how a
    /// catalogue formats a text served by its fallback language.
    pub fn format_in(
        &self,
        locale: &Locale,
        language: &Locale,
        args: &[(&str, Arg<'_>)],
        pseudo: Option<Pseudo>,
        out: &mut String,
    ) {
        let start = out.len();
        if pseudo.is_some_and(|pseudo| pseudo.brackets) {
            out.push('[');
        }
        Context {
            locale,
            language,
            args,
            pseudo,
        }
        .format(&self.parts, None, out);
        if let Some(pseudo) = pseudo {
            pseudo::finish(pseudo, start, out);
        }
    }

    /// The message formatted into a new string.
    #[must_use]
    pub fn format_to_string(&self, locale: &Locale, args: &[(&str, Arg<'_>)]) -> String {
        let mut out = String::new();
        self.format(locale, args, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locale(tag: &str) -> Locale {
        Locale::parse(tag).expect("a valid tag")
    }

    fn format(tag: &str, pattern: &str, args: &[(&str, Arg<'_>)]) -> String {
        Message::parse(pattern)
            .expect("a valid pattern")
            .format_to_string(&locale(tag), args)
    }

    #[test]
    fn arguments_by_name_and_position_and_number_styles() {
        assert_eq!(
            format(
                "en",
                "Hello, {name}! You have {points, number} points.",
                &[("name", "Ada".into()), ("points", 12_500.into())]
            ),
            "Hello, Ada! You have 12,500 points."
        );
        assert_eq!(
            format(
                "tr",
                "{0}. bölüm, sayfa {1}/{2}",
                &[("", 3.into()), ("", 2.into()), ("", 7.into())]
            ),
            "3. bölüm, sayfa 2/7"
        );
        assert_eq!(format("de", "{n}", &[("n", 1234.5.into())]), "1.234,5");
        assert_eq!(
            format("en", "{n, number, integer}", &[("n", 2.6.into())]),
            "3"
        );
        assert_eq!(
            format("tr", "{r, number, percent}", &[("r", 0.25.into())]),
            "%25"
        );
        assert_eq!(format("en", "{year}", &[("year", "2024".into())]), "2024");
        assert_eq!(
            format(
                "tr",
                "{gold, number, compact} altın",
                &[("gold", 1_234_567.into())]
            ),
            "1,2\u{a0}Mn altın"
        );
        assert_eq!(
            format("en", "{missing} stays visible", &[]),
            "{missing} stays visible"
        );
        assert_eq!(format("en", "", &[]), "");
        // Apostrophes: doubled, quoting syntax, and plain.
        assert_eq!(
            format("en", "It''s '{'not an argument'}' and don't worry", &[]),
            "It's {not an argument} and don't worry"
        );
        let plain = Message::parse("Just '{text}'").unwrap();
        assert_eq!(plain.plain_text(), Some("Just {text}"));
        assert_eq!(Message::parse("{a}").unwrap().plain_text(), None);
        assert_eq!(
            Message::literal("{raw}").format_to_string(&Locale::EN, &[]),
            "{raw}"
        );
    }

    #[test]
    fn plurals_select_the_languages_category() {
        let en = "{count, plural, =0 {No items} one {# item} other {# items}}";
        let counts = |tag: &str, pattern: &str, values: &[i64]| -> Vec<String> {
            values
                .iter()
                .map(|&value| format(tag, pattern, &[("count", value.into())]))
                .collect()
        };
        assert_eq!(
            counts("en", en, &[0, 1, 2, 1500]),
            ["No items", "1 item", "2 items", "1,500 items"]
        );

        let ru = "{count, plural, one {# предмет} few {# предмета} many {# предметов} other {# предмета}}";
        assert_eq!(
            counts("ru", ru, &[1, 2, 5, 11, 21, 22, 25]),
            [
                "1 предмет",
                "2 предмета",
                "5 предметов",
                "11 предметов",
                "21 предмет",
                "22 предмета",
                "25 предметов"
            ]
        );
        let pl = "{count, plural, one {# plik} few {# pliki} many {# plików} other {# pliku}}";
        assert_eq!(
            counts("pl", pl, &[1, 3, 5, 22]),
            ["1 plik", "3 pliki", "5 plików", "22 pliki"]
        );
        let ar =
            "{count, plural, zero {صفر} one {واحد} two {اثنان} few {قليل} many {كثير} other {آخر}}";
        assert_eq!(
            counts("ar", ar, &[0, 1, 2, 5, 50, 100]),
            ["صفر", "واحد", "اثنان", "قليل", "كثير", "آخر"]
        );
        // Turkish nouns stay singular after a number: one form serves.
        assert_eq!(
            counts("tr", "{count, plural, other {# elma}}", &[1, 7]),
            ["1 elma", "7 elma"]
        );
        assert_eq!(
            counts("ja", "{count, plural, other {#個}}", &[1, 3]),
            ["1個", "3個"]
        );
        // A category the message does not have falls back to `other`.
        assert_eq!(
            counts("ru", "{count, plural, one {один} other {много}}", &[5]),
            ["много"]
        );
        // French treats 0 and 1.5 as singular.
        let fr = "{count, plural, one {# jour} other {# jours}}";
        assert_eq!(format("fr", fr, &[("count", 0.into())]), "0 jour");
        assert_eq!(format("fr", fr, &[("count", 1.5.into())]), "1,5 jour");
        assert_eq!(format("fr", fr, &[("count", 2.into())]), "2 jours");

        // Offsets, ordinals, nesting and select.
        let party = "{guests, plural, offset:1 =0 {Nobody} =1 {{host}} one {{host} and one other} other {{host} and # others}}";
        let guests = |n: i64| format("en", party, &[("guests", n.into()), ("host", "Ada".into())]);
        assert_eq!(
            [guests(0), guests(1), guests(2), guests(4)],
            ["Nobody", "Ada", "Ada and one other", "Ada and 3 others"]
        );
        let place = "{n, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}";
        let places: Vec<String> = [1, 2, 3, 4, 11, 22, 103]
            .iter()
            .map(|&n: &i64| format("en", place, &[("n", n.into())]))
            .collect();
        assert_eq!(
            places,
            ["1st", "2nd", "3rd", "4th", "11th", "22nd", "103rd"]
        );
        let nested = "{gender, select, female {{n, plural, one {She has # cat} other {She has # cats}}} male {He has {n} cats} other {They have {n} cats}}";
        assert_eq!(
            format(
                "en",
                nested,
                &[("gender", "female".into()), ("n", 1.into())]
            ),
            "She has 1 cat"
        );
        assert_eq!(
            format("en", nested, &[("gender", "male".into()), ("n", 2.into())]),
            "He has 2 cats"
        );
        assert_eq!(
            format(
                "en",
                nested,
                &[("gender", "unknown".into()), ("n", 2.into())]
            ),
            "They have 2 cats"
        );
        assert_eq!(format("en", nested, &[("n", 2.into())]), "They have 2 cats");
        // A literal '#' outside a plural, and a quoted one inside.
        assert_eq!(format("en", "Room #{n}", &[("n", 4.into())]), "Room #4");
        assert_eq!(
            format("en", "{n, plural, other {'#'# is #}}", &[("n", 4.into())]),
            "#4 is 4"
        );
    }

    /// Patterns assembled at random from the syntax's own pieces either
    /// parse or are refused at an offset inside the pattern; whatever
    /// parses formats, with any arguments, in any language.
    #[test]
    fn arbitrary_patterns_never_panic() {
        const PIECES: [&str; 24] = [
            "{",
            "}",
            ",",
            "#",
            "'",
            "''",
            " ",
            "n",
            "name",
            "0",
            "plural",
            "select",
            "selectordinal",
            "number",
            "integer",
            "percent",
            "offset:1",
            "=0",
            "one",
            "other",
            "few",
            "text",
            "ğ",
            "日本",
        ];
        let mut state = 0x1234_5678_9ABC_DEF1_u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % 4096).unwrap() % bound
        };
        let locales = ["en", "tr", "ru", "ar", "ja", "fr"].map(locale);
        let args: [&[(&str, Arg<'_>)]; 4] = [
            &[],
            &[("n", Arg::Int(3)), ("name", Arg::Text("x"))],
            &[("n", Arg::Float(-1.5)), ("0", Arg::Text("7"))],
            &[("n", Arg::Text("many")), ("name", Arg::Int(i64::MIN))],
        ];
        let mut parsed = 0;
        for _ in 0..20_000 {
            let pattern: String = (0..next(14)).map(|_| PIECES[next(PIECES.len())]).collect();
            match Message::parse(&pattern) {
                Ok(message) => {
                    parsed += 1;
                    for locale in &locales {
                        for arguments in args {
                            let _ = message.format_to_string(locale, arguments);
                        }
                    }
                }
                Err(error) => assert!(
                    matches!(error, L10nError::InvalidMessage { at, .. } if at <= pattern.len()),
                    "{pattern:?} gave {error:?}"
                ),
            }
        }
        assert!(
            parsed > 1000,
            "the generator should produce valid patterns too"
        );
    }

    #[test]
    fn malformed_patterns_are_refused_with_a_position() {
        let reason = |pattern: &str| {
            let text = Message::parse(pattern)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            let (head, reason) = text.split_once(": ").unwrap_or(("", "parsed"));
            let at = head
                .trim_start_matches("malformed message at byte ")
                .parse()
                .unwrap_or(usize::MAX);
            (at, reason.to_owned())
        };
        assert_eq!(
            reason("Hello {name").1,
            "expected ',' or '}' after the argument name"
        );
        assert_eq!(
            reason("Hello }"),
            (6, "a '}' with no '{' before it".to_owned())
        );
        assert_eq!(reason("{}").1, "an argument has no name");
        assert_eq!(reason("{n, date}").1, "an unknown argument type");
        assert_eq!(reason("{n, number, fancy}").1, "an unknown number style");
        assert_eq!(
            reason("{n, plural, one {x}}").1,
            "a plural needs an 'other' form"
        );
        assert_eq!(
            reason("{n, plural, lots {x} other {y}}").1,
            "an unknown plural category"
        );
        assert_eq!(
            reason("{n, plural, one {x} one {y} other {z}}").1,
            "a plural category is given twice"
        );
        assert_eq!(
            reason("{n, plural, =x {a} other {b}}").1,
            "an exact plural form needs a whole number after '='"
        );
        assert_eq!(
            reason("{g, select, a {x}}").1,
            "a select needs an 'other' choice"
        );
        assert_eq!(reason("{g, select, other {x").1, "a '{' is never closed");
        let deep = "{a, select, other {".repeat(MAX_NESTING + 1);
        assert_eq!(reason(&deep).1, "arguments are nested too deeply");
    }
}
