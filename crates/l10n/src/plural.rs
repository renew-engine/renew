//! Plural categories, by the Unicode CLDR rules.
//!
//! Languages disagree about how many grammatical numbers there are.
//! English has two ("1 item", "2 items"); Russian and Polish have four,
//! chosen by the last digits; Arabic has six; Japanese has one. CLDR
//! names the possibilities `zero`, `one`, `two`, `few`, `many` and
//! `other`, and gives each language a rule that sorts every number into
//! one of them. A message supplies one text per category its language
//! uses, and this module does the sorting.
//!
//! The rules are written in terms of a number's *operands*: `n` its
//! absolute value, `i` its integer digits, `v` the count of visible
//! fraction digits, `f` those fraction digits as an integer. A fraction
//! is "visible" as the number would be printed: `1.5` has one fraction
//! digit and `1.0`, which prints as `1`, has none.

use crate::locale::Locale;
use core::fmt::Write as _;

/// One of the six CLDR plural categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluralCategory {
    /// `zero` (Arabic: exactly 0).
    Zero,
    /// `one` (the singular, in most languages that have one).
    One,
    /// `two` (the dual: Arabic, Hebrew).
    Two,
    /// `few` (Russian 2–4, Polish 2–4, Arabic 3–10, …).
    Few,
    /// `many` (Russian 5–20, Arabic 11–99, …).
    Many,
    /// `other`: the general form. Every language has it.
    Other,
}

impl PluralCategory {
    /// All six, in CLDR's order.
    pub const ALL: [Self; 6] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Few,
        Self::Many,
        Self::Other,
    ];

    /// The category's keyword as it is written in a message.
    #[must_use]
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }

    /// The category a keyword names.
    #[must_use]
    pub fn from_keyword(keyword: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.keyword() == keyword)
    }

    /// The category's position in [`ALL`](Self::ALL).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// A number to format or to choose a plural form by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// A whole number.
    Int(i64),
    /// A number that may have a fraction.
    Float(f64),
}

macro_rules! number_from_small_ints {
    ($($kind:ty),*) => {$(
        impl From<$kind> for Number {
            fn from(value: $kind) -> Self {
                Self::Int(i64::from(value))
            }
        }
    )*};
}

number_from_small_ints!(i8, i16, i32, i64, u8, u16, u32);

impl From<u64> for Number {
    /// Values beyond `i64::MAX` saturate.
    fn from(value: u64) -> Self {
        Self::Int(i64::try_from(value).unwrap_or(i64::MAX))
    }
}

impl From<usize> for Number {
    /// Values beyond `i64::MAX` saturate.
    fn from(value: usize) -> Self {
        Self::Int(i64::try_from(value).unwrap_or(i64::MAX))
    }
}

impl From<f32> for Number {
    fn from(value: f32) -> Self {
        Self::Float(f64::from(value))
    }
}

impl From<f64> for Number {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

/// The CLDR plural operands of a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Operands {
    /// Integer digits.
    i: u64,
    /// Number of visible fraction digits.
    v: u32,
    /// Visible fraction digits as an integer.
    f: u64,
}

impl Operands {
    /// `n` equals the whole number `value` exactly.
    const fn n_is(self, value: u64) -> bool {
        self.f == 0 && self.i == value
    }

    /// `n` is a whole number (no non-zero fraction).
    const fn whole(self) -> bool {
        self.f == 0
    }
}

/// A fixed buffer for printing a float without allocating.
struct DigitBuffer {
    bytes: [u8; 400],
    len: usize,
}

impl core::fmt::Write for DigitBuffer {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(core::fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn operands(number: Number) -> Operands {
    match number {
        Number::Int(value) => Operands {
            i: value.unsigned_abs(),
            v: 0,
            f: 0,
        },
        Number::Float(value) => {
            if !value.is_finite() {
                // Never reached through `plural_category`, which answers
                // `other` for these before asking.
                return Operands { i: 0, v: 1, f: 1 };
            }
            // The shortest decimal text is how the number will be shown,
            // so its digits are the operands.
            let mut buffer = DigitBuffer {
                bytes: [0; 400],
                len: 0,
            };
            let _ = write!(buffer, "{}", value.abs());
            let text = buffer
                .bytes
                .get(..buffer.len)
                .and_then(|bytes| core::str::from_utf8(bytes).ok())
                .unwrap_or("0");
            let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
            // Keep what fits; digits beyond 18 cannot change a rule
            // that looks at the last two.
            let fraction = fraction.get(..fraction.len().min(18)).unwrap_or("");
            let tail = |digits: &str| {
                let start = digits.len().saturating_sub(18);
                digits
                    .get(start..)
                    .unwrap_or("0")
                    .parse::<u64>()
                    .unwrap_or(0)
            };
            // An integer part of more than 18 digits keeps its last 18
            // (every rule looks at most at `i % 1000000`) plus 10^18, so
            // it still compares as large: 1e18 is not `i = 0`.
            let i = if whole.len() > 18 {
                1_000_000_000_000_000_000 + tail(whole)
            } else {
                tail(whole)
            };
            Operands {
                i,
                v: u32::try_from(fraction.len()).unwrap_or(18),
                f: if fraction.is_empty() {
                    0
                } else {
                    tail(fraction)
                },
            }
        }
    }
}

/// The Slavic pattern shared by Russian and Ukrainian.
const fn east_slavic(o: Operands) -> PluralCategory {
    let (i10, i100) = (o.i % 10, o.i % 100);
    if o.v != 0 {
        PluralCategory::Other
    } else if i10 == 1 && i100 != 11 {
        PluralCategory::One
    } else if matches!(i10, 2..=4) && !matches!(i100, 12..=14) {
        PluralCategory::Few
    } else {
        PluralCategory::Many
    }
}

/// The compact-number rule several Romance languages share: whole
/// millions take `many` ("1 000 000 de …").
const fn romance_many(o: Operands) -> bool {
    o.v == 0 && o.i != 0 && o.i.is_multiple_of(1_000_000)
}

fn cardinal(language: &str, region: Option<&str>, o: Operands) -> PluralCategory {
    use PluralCategory::{Few, Many, One, Other, Two, Zero};
    let one_if = |condition: bool| if condition { One } else { Other };
    let one_or_many = |condition: bool| {
        if condition {
            One
        } else if romance_many(o) {
            Many
        } else {
            Other
        }
    };
    match language {
        // No plural forms at all.
        "ja" | "ko" | "zh" | "th" | "id" | "ms" | "km" | "lo" | "my" | "vi" => Other,
        // one: n = 1
        "tr" | "az" | "hu" | "el" | "bg" | "nb" | "nn" | "no" | "eu" | "ka" | "kk" | "ky"
        | "mn" | "uz" | "sq" => one_if(o.n_is(1)),
        // one: n = 1, plus the Romance `many`
        "es" => one_or_many(o.n_is(1)),
        // one: i = 0 or i = 1
        "fr" => one_or_many(o.i <= 1),
        "pt" if region != Some("PT") => one_or_many(o.i <= 1),
        // one: i = 1 and v = 0
        "it" | "pt" | "ca" => one_or_many(o.i == 1 && o.v == 0),
        // one: i = 0 or n = 1
        "hi" | "bn" | "fa" | "gu" | "kn" | "zu" => one_if(o.i == 0 || o.n_is(1)),
        // one: n = 1 or (t != 0 and i = 0, 1)
        "da" => one_if(o.n_is(1) || (o.f != 0 && o.i <= 1)),
        "ru" | "uk" => east_slavic(o),
        "pl" => {
            let (i10, i100) = (o.i % 10, o.i % 100);
            if o.v != 0 {
                Other
            } else if o.i == 1 {
                One
            } else if matches!(i10, 2..=4) && !matches!(i100, 12..=14) {
                Few
            } else {
                Many
            }
        }
        "cs" | "sk" => {
            if o.v != 0 {
                Many
            } else if o.i == 1 {
                One
            } else if matches!(o.i, 2..=4) {
                Few
            } else {
                Other
            }
        }
        "ro" | "mo" => {
            let n100 = o.i % 100;
            if o.i == 1 && o.v == 0 {
                One
            } else if o.v != 0 || o.i == 0 || matches!(n100, 1..=19) {
                Few
            } else {
                Other
            }
        }
        "hr" | "sr" | "bs" => {
            let last = |value: u64| (value % 10, value % 100);
            let one = |(d10, d100): (u64, u64)| d10 == 1 && d100 != 11;
            let few = |(d10, d100): (u64, u64)| matches!(d10, 2..=4) && !matches!(d100, 12..=14);
            if (o.v == 0 && one(last(o.i))) || (o.v != 0 && one(last(o.f))) {
                One
            } else if (o.v == 0 && few(last(o.i))) || (o.v != 0 && few(last(o.f))) {
                Few
            } else {
                Other
            }
        }
        "ar" => {
            let n100 = o.i % 100;
            if !o.whole() {
                Other
            } else if o.i == 0 {
                Zero
            } else if o.i == 1 {
                One
            } else if o.i == 2 {
                Two
            } else if matches!(n100, 3..=10) {
                Few
            } else if matches!(n100, 11..=99) {
                Many
            } else {
                Other
            }
        }
        "he" | "iw" => {
            if (o.i == 1 && o.v == 0) || (o.i == 0 && o.v != 0) {
                One
            } else if o.i == 2 && o.v == 0 {
                Two
            } else {
                Other
            }
        }
        // one: i = 1 and v = 0 — English, German, Dutch, Swedish,
        // Finnish and most others; also the rule for a language this
        // table does not know.
        _ => one_if(o.i == 1 && o.v == 0),
    }
}

/// The plural category `number` takes in `locale`'s language, for
/// counting things ("3 items").
///
/// Covers English, Turkish, German, French, Spanish, Italian,
/// Portuguese (Brazilian and European), Russian, Polish, Japanese,
/// Korean, Chinese and Arabic, and a further set listed in the crate's
/// README. A language not in the table uses the English rule.
///
/// The sign is ignored. NaN and the infinities are `other` everywhere.
#[must_use]
pub fn plural_category(locale: &Locale, number: Number) -> PluralCategory {
    if matches!(number, Number::Float(value) if !value.is_finite()) {
        return PluralCategory::Other;
    }
    cardinal(locale.language(), locale.region(), operands(number))
}

/// The plural category `n` takes in `locale`'s language, for ordering
/// things ("3rd place").
///
/// The CLDR ordinal rules of English (1st, 2nd, 3rd, 4th), French
/// (1er), Italian, Swedish, Hungarian, Catalan, Malay, Vietnamese,
/// Ukrainian, Romanian, Hindi, Bengali and Azerbaijani are built in.
/// Every other language answers [`PluralCategory::Other`], which is
/// right for those CLDR gives no ordinal forms (Spanish, German,
/// Turkish, Russian, Japanese, …) and the general form for the rest.
#[must_use]
pub fn ordinal_category(locale: &Locale, n: u64) -> PluralCategory {
    use PluralCategory::{Few, Many, One, Other, Two};
    let (n10, n100) = (n % 10, n % 100);
    match locale.language() {
        "en" => match (n10, n100) {
            (1, d) if d != 11 => One,
            (2, d) if d != 12 => Two,
            (3, d) if d != 13 => Few,
            _ => Other,
        },
        "ca" => match n {
            1 | 3 => One,
            2 => Two,
            4 => Few,
            _ => Other,
        },
        "fr" | "ms" | "vi" | "ro" if n == 1 => One,
        "uk" if n10 == 3 && n100 != 13 => Few,
        "hi" | "bn" => match n {
            1 => One,
            5 | 7..=10 if locale.language() == "bn" => One,
            2 | 3 => Two,
            4 => Few,
            6 => Many,
            _ => Other,
        },
        "az" => {
            let n1000 = n % 1000;
            if matches!(n10, 1 | 2 | 5 | 7 | 8) || matches!(n100, 20 | 50 | 70 | 80) {
                One
            } else if matches!(n10, 3 | 4) || (n1000 != 0 && n1000.is_multiple_of(100)) {
                Few
            } else if n == 0 || n10 == 6 || matches!(n100, 40 | 60 | 90) {
                Many
            } else {
                Other
            }
        }
        "hu" if matches!(n, 1 | 5) => One,
        "it" if matches!(n, 8 | 11 | 80 | 800) => Many,
        "sv" if matches!(n10, 1 | 2) && !matches!(n100, 11 | 12) => One,
        _ => Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PluralCategory::{Few, Many, One, Other, Two};

    /// Check a language against `number:category` samples, separated by
    /// spaces. A number with a point is passed as a float; a whole one
    /// is also checked negated, since the sign never matters.
    fn check(tag: &str, samples: &str) {
        let locale = Locale::parse(tag).expect("a valid tag");
        for sample in samples.split_whitespace() {
            let (text, keyword) = sample.split_once(':').expect("number:category");
            let expected = PluralCategory::from_keyword(keyword).expect("a category keyword");
            if let Ok(whole) = text.parse::<i64>() {
                assert_eq!(
                    plural_category(&locale, whole.into()),
                    expected,
                    "{tag} {sample}"
                );
                assert_eq!(
                    plural_category(&locale, (-whole).into()),
                    expected,
                    "{tag} -{sample}"
                );
            } else {
                let float: f64 = text.parse().expect("a number");
                assert_eq!(
                    plural_category(&locale, float.into()),
                    expected,
                    "{tag} {sample}"
                );
            }
        }
    }

    /// Each required language's rule, against the sample numbers CLDR
    /// publishes for it.
    #[test]
    fn cardinal_rules_match_cldr_samples_for_the_required_languages() {
        check(
            "en",
            "0:other 1:one 2:other 11:other 21:other 100:other 1.0:one 1.5:other 0.5:other",
        );
        check("de", "0:other 1:one 2:other 101:other 1.5:other 1.0:one");
        check(
            "tr",
            "0:other 1:one 2:other 5:other 21:other 1.0:one 1.5:other 0.1:other",
        );
        check(
            "fr",
            "0:one 1:one 2:other 17:other 1000000:many 2000000:many 1000001:other",
        );
        check("fr", "0.0:one 0.5:one 1.5:one 1.99:one 2.0:other 2.5:other");
        check(
            "es",
            "0:other 1:one 2:other 1000000:many 3000000:many 1.0:one 1.5:other 0.0:other",
        );
        check(
            "it",
            "0:other 1:one 2:other 1000000:many 1.5:other 0.5:other",
        );
        check(
            "pt",
            "0:one 1:one 2:other 1000000:many 0.5:one 1.5:one 2.5:other",
        );
        check("pt-PT", "0:other 1:one 2:other 1000000:many 1.5:other");
        // Vietnamese has one form for every count.
        check("vi", "0:other 1:other 2:other 1.5:other");
        check(
            "ru",
            "0:many 1:one 2:few 4:few 5:many 11:many 12:many 14:many 20:many 21:one",
        );
        check(
            "ru",
            "22:few 25:many 101:one 111:many 112:many 122:few 1.5:other 0.1:other 21.0:one",
        );
        check(
            "pl",
            "0:many 1:one 2:few 4:few 5:many 12:many 14:many 21:many 22:few 24:few",
        );
        check(
            "pl",
            "25:many 101:many 102:few 112:many 1.5:other 1.0:one 0.5:other",
        );
        check("ja", "0:other 1:other 2:other 100:other 1.5:other");
        check("ko", "0:other 1:other 5:other");
        check("zh", "0:other 1:other 5:other");
        check(
            "ar",
            "0:zero 1:one 2:two 3:few 10:few 11:many 99:many 100:other 101:other 102:other",
        );
        check(
            "ar",
            "103:few 110:few 111:many 199:many 200:other 1.5:other 0.1:other 3.0:few 2.0:two",
        );
    }

    #[test]
    fn cardinal_rules_for_the_further_languages() {
        check("uk", "1:one 3:few 5:many 21:one 1.5:other");
        check("cs", "1:one 2:few 4:few 5:other 0:other 1.5:many 0.1:many");
        check("sk", "1:one 3:few 7:other");
        check(
            "ro",
            "1:one 0:few 2:few 19:few 20:other 101:few 120:other 1.5:few",
        );
        check(
            "hr",
            "1:one 2:few 5:other 21:one 22:few 11:other 0.1:one 0.2:few 0.5:other",
        );
        check("he", "1:one 2:two 3:other 0:other");
        check("da", "1:one 2:other 1.0:one 0.1:one 1.6:one 2.5:other");
        check("hi", "0:one 1:one 2:other 0.5:one");
        check("nl", "1:one 2:other 0:other");
        check("sv", "1:one 0:other");
        check("hu", "1:one 2:other");
        check("th", "1:other 2:other");
        // A language the table does not know uses the English rule.
        check("xx", "1:one 2:other");
        let en = Locale::EN;
        assert_eq!(plural_category(&en, f64::NAN.into()), Other);
        assert_eq!(
            plural_category(&Locale::parse("fr").unwrap(), f64::INFINITY.into()),
            Other
        );
        assert_eq!(plural_category(&en, 1_u8.into()), One);
        assert_eq!(plural_category(&en, u64::MAX.into()), Other);
    }

    #[test]
    fn huge_floats_keep_a_large_integer_part() {
        let french = Locale::parse("fr").unwrap();
        let portuguese = Locale::parse("pt").unwrap();
        for value in [1e18, 1e19, 3e20, 1e300, f64::MAX] {
            assert_eq!(
                plural_category(&french, Number::Float(value)),
                Many,
                "{value}"
            );
            assert_eq!(
                plural_category(&portuguese, Number::Float(value)),
                Many,
                "{value}"
            );
        }
        assert_eq!(
            plural_category(&french, Number::Int(1_000_000_000_000_000_000)),
            Many
        );
        let english = Locale::EN;
        assert_eq!(plural_category(&english, Number::Float(1e19)), Other);
        // NaN, the infinities, zero and negative zero never panic.
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -0.0,
            f64::MIN_POSITIVE,
        ] {
            let _ = plural_category(&french, Number::Float(value));
        }
    }

    #[test]
    fn ordinal_rules_cover_english_suffixes() {
        let ordinal = |tag: &str, n: u64| ordinal_category(&Locale::parse(tag).expect("a tag"), n);
        for (n, keyword) in [
            (1, "one"),
            (2, "two"),
            (3, "few"),
            (4, "other"),
            (11, "other"),
            (12, "other"),
            (13, "other"),
            (21, "one"),
            (22, "two"),
            (23, "few"),
            (101, "one"),
            (111, "other"),
            (112, "other"),
            (113, "other"),
        ] {
            assert_eq!(
                Some(ordinal("en", n)),
                PluralCategory::from_keyword(keyword),
                "{n}"
            );
        }
        assert_eq!((ordinal("fr", 1), ordinal("fr", 2)), (One, Other));
        assert_eq!((ordinal("it", 8), ordinal("it", 9)), (Many, Other));
        assert_eq!(
            (ordinal("sv", 1), ordinal("sv", 11), ordinal("sv", 3)),
            (One, Other, Other)
        );
        assert_eq!(ordinal("tr", 1), Other);
        // CLDR gives Spanish no ordinal forms (primer/tercer is not one).
        assert_eq!([1, 3, 21].map(|n| ordinal("es", n)), [Other; 3]);
        assert_eq!(
            [3, 13, 23, 1].map(|n| ordinal("uk", n)),
            [Few, Other, Few, Other]
        );
        assert_eq!([1, 2].map(|n| ordinal("ro", n)), [One, Other]);
        assert_eq!(
            [1, 2, 3, 4, 5, 6, 7].map(|n| ordinal("hi", n)),
            [One, Two, Two, Few, Other, Many, Other]
        );
        assert_eq!(
            [1, 5, 7, 10, 11, 6].map(|n| ordinal("bn", n)),
            [One, One, One, One, Other, Many]
        );
        assert_eq!(
            [1, 3, 6, 9, 20, 40, 100, 0].map(|n| ordinal("az", n)),
            [One, Few, Many, Other, One, Many, Few, Many]
        );
        assert_eq!((ordinal("hu", 5), ordinal("hu", 2)), (One, Other));
        assert_eq!(
            [1, 2, 3, 4, 5].map(|n| ordinal("ca", n)),
            [One, Two, One, Few, Other]
        );
        for tag in ["de", "pt", "ru", "pl", "ja", "ko", "zh", "ar", "nl"] {
            assert_eq!(ordinal(tag, 1), Other, "{tag}");
        }
        assert_eq!(PluralCategory::from_keyword("few"), Some(Few));
        assert_eq!(PluralCategory::from_keyword("several"), None);
    }

    #[test]
    fn operands_of_a_non_finite_float_are_a_neutral_fraction() {
        assert_eq!(
            operands(Number::Float(f64::NAN)),
            Operands { i: 0, v: 1, f: 1 }
        );
        assert_eq!(
            operands(Number::Float(f64::INFINITY)),
            Operands { i: 0, v: 1, f: 1 }
        );
    }
}
