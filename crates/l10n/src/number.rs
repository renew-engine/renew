//! Numbers written the way a language writes them.
//!
//! `1234567.5` is `1,234,567.5` in English, `1.234.567,5` in German and
//! Turkish, `1 234 567,5` in French and Russian (with a no-break space).
//! A percentage is `50%` in English, `%50` in Turkish and `50 %` in
//! German. This module holds those conventions for the languages the
//! crate covers and applies them without allocating.

use crate::locale::Locale;
use crate::plural::Number;
use core::fmt::Write as _;

/// Where the percent sign goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Percent {
    /// `50%`
    Suffix,
    /// `50 %`, with the given separator before the sign.
    Spaced(&'static str),
    /// `%50`
    Prefix,
}

/// How one language writes numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Symbols {
    decimal: char,
    /// The thousands separator.
    group: &'static str,
    /// The fewest integer digits a number must have before it is
    /// grouped at all: with 2, `1234` stays whole and `12345` becomes
    /// `12 345`.
    min_grouped_digits: usize,
    percent: Percent,
    /// What is written in front of a negative number.
    minus: &'static str,
}

const NBSP: &str = "\u{a0}";
const NARROW_NBSP: &str = "\u{202f}";

/// The conventions of `locale`, as CLDR records them for the Western
/// digits: decimal mark, thousands separator, the least number of
/// digits before the separator for grouping to start (CLDR's
/// `minimumGroupingDigits`), where the percent sign goes, and the minus
/// sign.
fn symbols_for(locale: &Locale) -> Symbols {
    use Percent::{Prefix, Spaced, Suffix};
    let spaced = Spaced(NBSP);
    let region = locale.region();
    let (decimal, group, min_digits, percent) = match (locale.language(), region) {
        ("tr", _) => (',', ".", 1, Prefix),
        ("de" | "en", Some("CH" | "LI")) => ('.', "'", 1, Suffix),
        ("it", Some("CH")) => ('.', "'", 2, Suffix),
        ("fr", Some("CH")) => (',', "'", 1, Suffix),
        ("de", Some("AT"))
        | ("fr", Some("CA"))
        | ("ru" | "cs" | "sk" | "sv" | "nb" | "nn" | "no" | "fi" | "lt", _) => {
            (',', NBSP, 1, spaced)
        }
        ("fr", _) => (',', NARROW_NBSP, 1, spaced),
        ("de" | "da" | "ro" | "hr" | "ca", _) => (',', ".", 1, spaced),
        // Spain groups from five digits; Mexico, the United States and
        // the Latin American default write numbers the English way; the
        // southern countries keep the comma but group from four.
        ("es", _) => match region {
            Some("419" | "MX" | "US") => ('.', ",", 1, Suffix),
            Some("AR" | "CO" | "CL") => (',', ".", 1, Suffix),
            _ => (',', ".", 2, spaced),
        },
        ("sl", _) => (',', ".", 2, spaced),
        ("it", _) => (',', ".", 2, Suffix),
        ("pt", Some("PT")) | ("pl" | "hu" | "bg" | "et" | "lv" | "sq" | "ka", _) => {
            (',', NBSP, 2, Suffix)
        }
        ("en", Some("ZA")) | ("uk" | "kk", _) => (',', NBSP, 1, Suffix),
        ("pt" | "nl" | "id" | "el" | "vi" | "sr" | "bs" | "az", _) => (',', ".", 1, Suffix),
        // English, Japanese, Korean, Chinese, Arabic (with Western
        // digits), Hebrew, Hindi, Thai, Malay and anything not listed.
        _ => ('.', ",", 1, Suffix),
    };
    let minus = match locale.language() {
        "sv" | "nb" | "nn" | "no" | "fi" | "hr" | "sl" | "et" | "lt" => "\u{2212}",
        // A left-to-right mark keeps the sign on the number's left in
        // right-to-left text.
        "ar" | "he" | "iw" => "\u{200e}-",
        _ => "-",
    };
    Symbols {
        decimal,
        group,
        min_grouped_digits: 3 + min_digits,
        percent,
        minus,
    }
}

/// A fixed buffer large enough for any `f64` printed in full.
struct DigitBuffer {
    bytes: [u8; 400],
    len: usize,
}

impl DigitBuffer {
    const fn new() -> Self {
        Self {
            bytes: [0; 400],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .unwrap_or("")
    }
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

/// Append the ASCII digits `whole` with `symbols`' grouping.
fn push_grouped(out: &mut String, whole: &str, symbols: Symbols) {
    if whole.len() < symbols.min_grouped_digits {
        // Too short to group under this language's rule.
        out.push_str(whole);
        return;
    }
    let lead = match whole.len() % 3 {
        0 => 3,
        partial => partial,
    };
    let (first, rest) = whole.split_at_checked(lead).unwrap_or((whole, ""));
    out.push_str(first);
    let mut rest = rest;
    while !rest.is_empty() {
        let (group, tail) = rest.split_at_checked(3).unwrap_or((rest, ""));
        out.push_str(symbols.group);
        out.push_str(group);
        rest = tail;
    }
}

/// Append an already-printed plain decimal (`-1234.50`) in the locale's
/// spelling, trimming fraction zeros down to `min_fraction` digits.
fn push_decimal_text(out: &mut String, plain: &str, min_fraction: usize, symbols: Symbols) {
    let (negative, unsigned) = match plain.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, plain),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let mut kept = fraction.len();
    while kept > min_fraction && fraction.as_bytes().get(kept - 1) == Some(&b'0') {
        kept -= 1;
    }
    let fraction = fraction.get(..kept).unwrap_or("");
    // A value that rounds to zero is written without a sign.
    let is_zero = whole
        .bytes()
        .chain(fraction.bytes())
        .all(|byte| byte == b'0');
    if negative && !is_zero {
        out.push_str(symbols.minus);
    }
    push_grouped(out, whole, symbols);
    if !fraction.is_empty() {
        out.push(symbols.decimal);
        out.push_str(fraction);
    }
}

/// Append `value` to `out` with the locale's thousands separators.
pub fn format_integer(locale: &Locale, value: i64, out: &mut String) {
    let mut digits = DigitBuffer::new();
    let _ = write!(digits, "{value}");
    push_decimal_text(out, digits.as_str(), 0, symbols_for(locale));
}

/// Append `value` to `out` with the locale's separators, rounded to at
/// most `max_fraction` fraction digits and padded with zeros to at least
/// `min_fraction`.
///
/// Rounding is to nearest, ties to even, on the exact binary value. NaN
/// is written `NaN` and the infinities `∞` and `-∞`.
pub fn format_decimal(
    locale: &Locale,
    value: f64,
    min_fraction: u8,
    max_fraction: u8,
    out: &mut String,
) {
    if value.is_nan() {
        out.push_str("NaN");
        return;
    }
    if value.is_infinite() {
        out.push_str(if value < 0.0 { "-∞" } else { "∞" });
        return;
    }
    let max_fraction = usize::from(max_fraction.max(min_fraction)).min(40);
    let mut digits = DigitBuffer::new();
    let _ = write!(digits, "{value:.max_fraction$}");
    push_decimal_text(
        out,
        digits.as_str(),
        usize::from(min_fraction).min(max_fraction),
        symbols_for(locale),
    );
}

/// Append `ratio` to `out` as a percentage (`0.5` is fifty percent) in
/// the locale's style, with at most `max_fraction` fraction digits.
pub fn format_percent(locale: &Locale, ratio: f64, max_fraction: u8, out: &mut String) {
    let symbols = symbols_for(locale);
    if symbols.percent == Percent::Prefix {
        out.push('%');
    }
    format_decimal(locale, ratio * 100.0, 0, max_fraction, out);
    match symbols.percent {
        Percent::Suffix => out.push('%'),
        Percent::Spaced(space) => {
            out.push_str(space);
            out.push('%');
        }
        Percent::Prefix => {}
    }
}

/// Append `number` to `out` the way a message's plain `{n}` or
/// `{n, number}` shows it: whole numbers grouped, fractions with up to
/// three digits.
pub fn format_number(locale: &Locale, number: Number, out: &mut String) {
    match number {
        Number::Int(value) => format_integer(locale, value, out),
        Number::Float(value) => format_decimal(locale, value, 0, 3, out),
    }
}

/// One step of a language's short scale: numbers with at least
/// `from_power + 1` integer digits are shown as a multiple of
/// `10^unit_power`, followed by `suffix` (which carries its own leading
/// space where the language writes one).
#[derive(Clone, Copy, Debug)]
struct CompactUnit {
    from_power: u32,
    unit_power: u32,
    suffix: &'static str,
}

const fn unit(from_power: u32, unit_power: u32, suffix: &'static str) -> CompactUnit {
    CompactUnit {
        from_power,
        unit_power,
        suffix,
    }
}

/// The four steps of a language that counts by thousands.
const fn thousands(
    thousand: &'static str,
    million: &'static str,
    billion: &'static str,
    trillion: &'static str,
) -> [CompactUnit; 4] {
    [
        unit(3, 3, thousand),
        unit(6, 6, million),
        unit(9, 9, billion),
        unit(12, 12, trillion),
    ]
}

/// The short scale of each language, as CLDR's short decimal formats
/// give it. Western languages step by thousands; Japanese, Korean and
/// Chinese by ten-thousands; German and Japanese do not abbreviate
/// thousands at all; Spanish counts thousands of millions.
fn compact_units(language: &str) -> &'static [CompactUnit] {
    const EN: [CompactUnit; 4] = thousands("K", "M", "B", "T");
    const TR: [CompactUnit; 4] = thousands("\u{a0}B", "\u{a0}Mn", "\u{a0}Mr", "\u{a0}Tn");
    const DE: [CompactUnit; 3] = [
        unit(6, 6, "\u{a0}Mio."),
        unit(9, 9, "\u{a0}Mrd."),
        unit(12, 12, "\u{a0}Bio."),
    ];
    const FR: [CompactUnit; 4] = thousands("\u{a0}k", "\u{a0}M", "\u{a0}Md", "\u{a0}Bn");
    const ES: [CompactUnit; 4] = [
        unit(3, 3, "\u{a0}mil"),
        unit(6, 6, "\u{a0}M"),
        unit(10, 9, "\u{a0}mil\u{a0}M"),
        unit(12, 12, "\u{a0}B"),
    ];
    const IT: [CompactUnit; 4] = thousands("K", "\u{a0}Mln", "\u{a0}Mld", "\u{a0}Bln");
    const PT: [CompactUnit; 4] = thousands("\u{a0}mil", "\u{a0}mi", "\u{a0}bi", "\u{a0}tri");
    const RU: [CompactUnit; 4] = thousands("\u{a0}тыс.", "\u{a0}млн", "\u{a0}млрд", "\u{a0}трлн");
    const PL: [CompactUnit; 4] = thousands("\u{a0}tys.", "\u{a0}mln", "\u{a0}mld", "\u{a0}bln");
    const JA: [CompactUnit; 4] = [
        unit(4, 4, "万"),
        unit(8, 8, "億"),
        unit(12, 12, "兆"),
        unit(16, 16, "京"),
    ];
    const KO: [CompactUnit; 4] = [
        unit(3, 3, "천"),
        unit(4, 4, "만"),
        unit(8, 8, "억"),
        unit(12, 12, "조"),
    ];
    const ZH: [CompactUnit; 3] = [unit(4, 4, "万"), unit(8, 8, "亿"), unit(12, 12, "万亿")];
    const AR: [CompactUnit; 4] =
        thousands("\u{a0}ألف", "\u{a0}مليون", "\u{a0}مليار", "\u{a0}ترليون");
    match language {
        "en" => &EN,
        "tr" => &TR,
        "de" => &DE,
        "fr" => &FR,
        "es" => &ES,
        "it" => &IT,
        "pt" => &PT,
        "ru" => &RU,
        "pl" => &PL,
        "ja" => &JA,
        "ko" => &KO,
        "zh" => &ZH,
        "ar" => &AR,
        _ => &[],
    }
}

/// How many decimal digits `value` has (1 for zero).
const fn digit_count(value: u128) -> u32 {
    match value.checked_ilog10() {
        Some(log) => log + 1,
        None => 1,
    }
}

/// `value` rounded to `digits` significant digits, ties to even.
fn round_significant(value: u128, digits: u32) -> u128 {
    let excess = digit_count(value).saturating_sub(digits);
    let step = 10_u128.pow(excess);
    let (quotient, remainder) = (value / step, value % step);
    let half = step / 2;
    let up = remainder > half || (remainder == half && step > 1 && quotient % 2 == 1);
    (quotient + u128::from(up)) * step
}

/// Append `value` to `out` in the locale's short form: `1.2K`, `3,4 Mn`,
/// `1.2万`.
///
/// The number is rounded to two significant digits while a single digit
/// leads (`1,234` is `1.2K`) and to a whole number of units after that
/// (`12,345` is `12K`), ties to even. Numbers too small for the
/// language's first unit are written in full, as is every number in a
/// language this crate has no short scale for (the scales are those of
/// English, Turkish, German, French, Spanish, Italian, Portuguese,
/// Russian, Polish, Japanese, Korean, Chinese and Arabic).
pub fn format_compact(locale: &Locale, value: i64, out: &mut String) {
    let units = compact_units(locale.language());
    let pick = |magnitude: u128| {
        let power = digit_count(magnitude) - 1;
        units
            .iter()
            .rev()
            .find(|unit| unit.from_power <= power)
            .map(|unit| (*unit, power))
    };
    let magnitude = u128::from(value.unsigned_abs());
    let Some((first, power)) = pick(magnitude) else {
        format_integer(locale, value, out);
        return;
    };
    // One leading digit keeps one fraction digit; more keep none.
    let leading = power - first.unit_power + 1;
    let rounded = round_significant(magnitude, leading.max(2));
    // Rounding can carry into the next unit: 999,950 is 1M, not 1000K.
    let (unit, _) = pick(rounded).unwrap_or((first, power));
    let scale = 10_u128.pow(unit.unit_power);
    let (whole, rest) = (rounded / scale, rounded % scale);
    let tenth = rest / (scale / 10).max(1);

    let symbols = symbols_for(locale);
    if value < 0 {
        out.push_str(symbols.minus);
    }
    let mut digits = DigitBuffer::new();
    let _ = write!(digits, "{whole}");
    push_grouped(out, digits.as_str(), symbols);
    if tenth != 0 {
        out.push(symbols.decimal);
        let _ = write!(out, "{tenth}");
    }
    // Arabic counts three to nine thousands with the plural of the word.
    let arabic_plural_thousands =
        unit.unit_power == 3 && tenth == 0 && (3..=9).contains(&whole) && locale.language() == "ar";
    out.push_str(if arabic_plural_thousands {
        "\u{a0}آلاف"
    } else {
        unit.suffix
    });
}

/// [`format_compact`] for a number that may have a fraction. Below one
/// thousand it keeps one fraction digit under ten and none above.
pub fn format_compact_number(locale: &Locale, number: Number, out: &mut String) {
    match number {
        Number::Int(value) => format_compact(locale, value, out),
        Number::Float(value) if value.is_finite() && value.abs() >= 999.5 => {
            // Past the range of an i64 the cast saturates, which is the
            // largest number this can show in any case.
            #[expect(clippy::cast_possible_truncation, reason = "saturating by definition")]
            let whole = value.round() as i64;
            format_compact(locale, whole, out);
        }
        Number::Float(value) => {
            let fraction = u8::from(value.abs() < 9.95);
            format_decimal(locale, value, 0, fraction, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_helpers_build_the_expected_steps_at_run_time() {
        let given = std::hint::black_box(("K", "M", "B", "T"));
        let built = thousands(given.0, given.1, given.2, given.3);
        let powers: Vec<(u32, u32, &str)> = built
            .iter()
            .map(|step| (step.from_power, step.unit_power, step.suffix))
            .collect();
        assert_eq!(
            powers,
            [(3, 3, "K"), (6, 6, "M"), (9, 9, "B"), (12, 12, "T")]
        );
        let single = unit(std::hint::black_box(10), 9, " x");
        assert_eq!(
            (single.from_power, single.unit_power, single.suffix),
            (10, 9, " x")
        );
    }

    fn locale(tag: &str) -> Locale {
        Locale::parse(tag).expect("a valid tag")
    }

    fn integer(tag: &str, value: i64) -> String {
        let mut out = String::new();
        format_integer(&locale(tag), value, &mut out);
        out
    }

    fn decimal(tag: &str, value: f64, min: u8, max: u8) -> String {
        let mut out = String::new();
        format_decimal(&locale(tag), value, min, max, &mut out);
        out
    }

    fn percent(tag: &str, ratio: f64) -> String {
        let mut out = String::new();
        format_percent(&locale(tag), ratio, 1, &mut out);
        out
    }

    #[test]
    fn integers_are_grouped_by_each_languages_convention() {
        assert_eq!(integer("en", 1_234_567), "1,234,567");
        assert_eq!(integer("en", -1_000), "-1,000");
        assert_eq!(integer("en", 999), "999");
        assert_eq!(integer("en", 0), "0");
        assert_eq!(integer("tr", 1_234_567), "1.234.567");
        assert_eq!(integer("de", 12_345), "12.345");
        assert_eq!(integer("de-CH", 12_345), "12'345");
        assert_eq!(integer("de-AT", 12_345), "12\u{a0}345");
        assert_eq!(integer("fr", 1_234_567), "1\u{202f}234\u{202f}567");
        assert_eq!(integer("fr-CA", 1_234), "1\u{a0}234");
        assert_eq!(integer("ru", 1_234_567), "1\u{a0}234\u{a0}567");
        assert_eq!(integer("ja", 100_000), "100,000");
        assert_eq!(integer("ko", 1_000), "1,000");
        assert_eq!(integer("zh", 1_000), "1,000");
        assert_eq!(integer("ar", 1_000), "1,000");
        assert_eq!(integer("pt-BR", 1_000), "1.000");
        // Spanish, Italian, Polish and European Portuguese leave four
        // digits alone and group from five.
        assert_eq!(integer("es", 1_234), "1234");
        assert_eq!(integer("es", 12_345), "12.345");
        assert_eq!(integer("it", 1_000), "1000");
        assert_eq!(integer("it", 10_000), "10.000");
        assert_eq!(integer("pl", 1_234), "1234");
        assert_eq!(integer("pl", 123_456), "123\u{a0}456");
        assert_eq!(integer("pt-PT", 9_999), "9999");
        assert_eq!(integer("pt-PT", 99_999), "99\u{a0}999");
        // Latin America does not follow Spain.
        assert_eq!(integer("es-MX", 1_234), "1,234");
        assert_eq!(integer("es-419", 1_234), "1,234");
        assert_eq!(integer("es-AR", 1_234), "1.234");
        assert_eq!(integer("en", i64::MIN), "-9,223,372,036,854,775,808");
        // The minus sign is the language's own too.
        assert_eq!(integer("sv", -1_234), "\u{2212}1\u{a0}234");
        assert_eq!(integer("ar", -5), "\u{200e}-5");
        assert_eq!(integer("tr", -5), "-5");
    }

    fn compact(tag: &str, value: i64) -> String {
        let mut out = String::new();
        format_compact(&locale(tag), value, &mut out);
        out
    }

    #[test]
    fn compact_numbers_use_each_languages_short_scale() {
        let english = [
            (0, "0"),
            (999, "999"),
            (1_000, "1K"),
            (1_234, "1.2K"),
            (1_250, "1.2K"),
            (1_350, "1.4K"),
            (12_345, "12K"),
            (123_456, "123K"),
            (999_949, "1M"),
            (999_950, "1M"),
            (1_500_000, "1.5M"),
            (2_000_000_000, "2B"),
            (7_800_000_000_000, "7.8T"),
            (1_000_000_000_000_000, "1,000T"),
            (-1_234, "-1.2K"),
        ];
        for (value, expected) in english {
            assert_eq!(compact("en", value), expected, "{value}");
        }
        assert_eq!(compact("tr", 1_234), "1,2\u{a0}B");
        assert_eq!(compact("tr", 3_400_000), "3,4\u{a0}Mn");
        assert_eq!(compact("tr", 5_600_000_000), "5,6\u{a0}Mr");
        // German writes thousands out and abbreviates from a million.
        assert_eq!(compact("de", 1_234), "1.234");
        assert_eq!(compact("de", 1_200_000), "1,2\u{a0}Mio.");
        assert_eq!(compact("de", 2_000_000_000), "2\u{a0}Mrd.");
        assert_eq!(compact("fr", 1_234), "1,2\u{a0}k");
        assert_eq!(compact("fr", 5_600_000_000), "5,6\u{a0}Md");
        // Spanish has no word for a thousand million shorter than that.
        assert_eq!(compact("es", 1_234), "1,2\u{a0}mil");
        assert_eq!(compact("es", 3_400_000), "3,4\u{a0}M");
        assert_eq!(compact("es", 5_600_000_000), "5600\u{a0}M");
        assert_eq!(compact("es", 12_000_000_000), "12\u{a0}mil\u{a0}M");
        assert_eq!(compact("es", 7_000_000_000_000), "7\u{a0}B");
        assert_eq!(compact("it", 1_234), "1,2K");
        assert_eq!(compact("it", 3_400_000), "3,4\u{a0}Mln");
        assert_eq!(compact("pt", 1_234), "1,2\u{a0}mil");
        assert_eq!(compact("pt", 2_000_000), "2\u{a0}mi");
        assert_eq!(compact("ru", 1_234), "1,2\u{a0}тыс.");
        assert_eq!(compact("ru", 3_000_000), "3\u{a0}млн");
        assert_eq!(compact("pl", 1_234), "1,2\u{a0}tys.");
        assert_eq!(compact("pl", 5_000_000_000), "5\u{a0}mld");
        // East Asian scales step by ten thousand.
        assert_eq!(compact("ja", 1_234), "1,234");
        assert_eq!(compact("ja", 12_345), "1.2万");
        assert_eq!(compact("ja", 99_999_999), "1億");
        assert_eq!(compact("ja", 123_456_789), "1.2億");
        assert_eq!(compact("ko", 1_234), "1.2천");
        assert_eq!(compact("ko", 12_345), "1.2만");
        assert_eq!(compact("ko", 1_234_567), "123만");
        assert_eq!(compact("zh", 12_345), "1.2万");
        assert_eq!(compact("zh", 1_200_000_000), "12亿");
        assert_eq!(compact("zh", 1_200_000_000_000), "1.2万亿");
        assert_eq!(compact("ar", 1_000), "1\u{a0}ألف");
        assert_eq!(compact("ar", 3_000), "3\u{a0}آلاف");
        assert_eq!(compact("ar", 3_500), "3.5\u{a0}ألف");
        assert_eq!(compact("ar", 12_000), "12\u{a0}ألف");
        assert_eq!(compact("ar", 2_000_000), "2\u{a0}مليون");
        // A language with no short scale here shows the whole number.
        assert_eq!(compact("sv", 1_234_567), "1\u{a0}234\u{a0}567");

        let mut out = String::new();
        format_compact_number(&locale("en"), Number::Float(1_234.5), &mut out);
        out.push('|');
        format_compact_number(&locale("en"), Number::Float(5.55), &mut out);
        out.push('|');
        format_compact_number(&locale("en"), Number::Float(55.5), &mut out);
        out.push('|');
        format_compact_number(&locale("en"), Number::Float(999.7), &mut out);
        assert_eq!(out, "1.2K|5.5|56|1K");
        assert_eq!(
            round_significant(u128::from(u64::MAX), 2),
            18_000_000_000_000_000_000
        );
    }

    #[test]
    fn decimals_round_trim_and_use_the_languages_separator() {
        assert_eq!(decimal("en", 1234.5, 0, 2), "1,234.5");
        assert_eq!(decimal("en", 1234.5, 2, 2), "1,234.50");
        assert_eq!(decimal("de", 1234.567, 0, 2), "1.234,57");
        assert_eq!(decimal("tr", 0.25, 0, 3), "0,25");
        assert_eq!(decimal("fr", -0.5, 0, 1), "-0,5");
        assert_eq!(decimal("en", 2.0, 0, 3), "2");
        assert_eq!(decimal("en", 2.0, 1, 3), "2.0");
        assert_eq!(
            decimal("en", -0.001, 0, 2),
            "0",
            "a rounded zero has no sign"
        );
        assert_eq!(decimal("en", 999.9996, 0, 3), "1,000");
        assert_eq!(decimal("en", f64::NAN, 0, 2), "NaN");
        assert_eq!(decimal("en", f64::NEG_INFINITY, 0, 2), "-∞");
        assert_eq!(decimal("en", 1e21, 0, 0), "1,000,000,000,000,000,000,000");
    }

    #[test]
    fn percentages_put_the_sign_where_the_language_does() {
        assert_eq!(percent("en", 0.5), "50%");
        assert_eq!(percent("tr", 0.5), "%50");
        assert_eq!(percent("de", 0.125), "12,5\u{a0}%");
        assert_eq!(percent("fr", 1.0), "100\u{a0}%");
        assert_eq!(percent("ru", 0.07), "7\u{a0}%");
        assert_eq!(percent("ja", 0.999), "99.9%");
        assert_eq!(percent("es", 0.5), "50\u{a0}%");
        assert_eq!(percent("it", 0.5), "50%");
        assert_eq!(percent("pt", 0.5), "50%");
        assert_eq!(percent("pl", 0.5), "50%");
        assert_eq!(percent("uk", 0.5), "50%");
        assert_eq!(percent("az", 0.5), "50%");
        assert_eq!(percent("ko", 0.5), "50%");
        assert_eq!(percent("ar", 0.5), "50%");
    }
}
