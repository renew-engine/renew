//! Locale identifiers and their fallback chains.

use crate::error::L10nError;
use core::fmt;

/// A locale: a language, optionally a script and a region.
///
/// Parsed from tags like `en`, `tr-TR`, `pt_BR` or `zh-Hant-TW` and kept
/// in canonical case (`language` lower, `Script` title, `REGION` upper).
/// Small and `Copy`: it is a key, not a string.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Locale {
    language: [u8; 3],
    script: [u8; 4],
    region: [u8; 3],
}

/// The text of a zero-padded subtag.
fn subtag(bytes: &[u8]) -> &str {
    let len = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    bytes
        .get(..len)
        .and_then(|used| core::str::from_utf8(used).ok())
        .unwrap_or("")
}

impl Locale {
    /// English, the usual language of last resort.
    pub const EN: Self = Self::from_language(*b"en");

    /// A locale that is only a two-letter language.
    const fn from_language(code: [u8; 2]) -> Self {
        Self {
            language: [code[0], code[1], 0],
            script: [0; 4],
            region: [0; 3],
        }
    }

    /// Parse a locale tag.
    ///
    /// Subtags may be separated by `-` or `_` and written in any case.
    /// The language is two or three letters; a four-letter subtag after
    /// it is a script; a two-letter or three-digit subtag is a region.
    /// Anything after those (variants, extensions) is accepted and
    /// ignored.
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidLocale`] for anything else.
    pub fn parse(tag: &str) -> Result<Self, L10nError> {
        let invalid = || L10nError::InvalidLocale {
            tag: tag.to_owned(),
        };
        let mut parts = tag.trim().split(['-', '_']);
        let language = parts.next().unwrap_or("");
        let letters = |text: &str| text.bytes().all(|byte| byte.is_ascii_alphabetic());
        if !(2..=3).contains(&language.len()) || !letters(language) {
            return Err(invalid());
        }
        let mut locale = Self {
            language: [0; 3],
            script: [0; 4],
            region: [0; 3],
        };
        for (slot, byte) in locale.language.iter_mut().zip(language.bytes()) {
            *slot = byte.to_ascii_lowercase();
        }
        let mut next = parts.next();
        if let Some(script) = next.filter(|part| part.len() == 4 && letters(part)) {
            for (index, (slot, byte)) in locale.script.iter_mut().zip(script.bytes()).enumerate() {
                *slot = if index == 0 {
                    byte.to_ascii_uppercase()
                } else {
                    byte.to_ascii_lowercase()
                };
            }
            next = parts.next();
        }
        let is_region = |part: &&str| {
            (part.len() == 2 && letters(part))
                || (part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit()))
        };
        if let Some(region) = next.filter(is_region) {
            for (slot, byte) in locale.region.iter_mut().zip(region.bytes()) {
                *slot = byte.to_ascii_uppercase();
            }
            next = parts.next();
        }
        // Whatever follows must at least look like subtags.
        let well_formed = |part: &str| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        };
        if next.into_iter().chain(parts).all(well_formed) {
            Ok(locale)
        } else {
            Err(invalid())
        }
    }

    /// The language subtag, lower case (`"tr"`).
    #[must_use]
    pub fn language(&self) -> &str {
        subtag(&self.language)
    }

    /// The script subtag, title case (`"Hant"`), if the tag had one.
    #[must_use]
    pub fn script(&self) -> Option<&str> {
        Some(subtag(&self.script)).filter(|script| !script.is_empty())
    }

    /// The region subtag, upper case (`"TR"`), if the tag had one.
    #[must_use]
    pub fn region(&self) -> Option<&str> {
        Some(subtag(&self.region)).filter(|region| !region.is_empty())
    }

    /// The next more general locale: `tr-TR` gives `tr`, `zh-Hant-TW`
    /// gives `zh-Hant`, and a bare language gives `None`.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        if self.region().is_some() {
            Some(Self {
                region: [0; 3],
                ..*self
            })
        } else if self.script().is_some() {
            Some(Self {
                script: [0; 4],
                ..*self
            })
        } else {
            None
        }
    }

    /// The order tables are searched in for this locale: itself, each
    /// parent, then `fallback` and each of its parents, without repeats.
    /// `tr-TR` with a fallback of `en` gives `tr-TR`, `tr`, `en`.
    #[must_use]
    pub fn chain(&self, fallback: &Self) -> Vec<Self> {
        let mut chain = Vec::with_capacity(6);
        for start in [*self, *fallback] {
            let mut current = Some(start);
            while let Some(locale) = current {
                if !chain.contains(&locale) {
                    chain.push(locale);
                }
                current = locale.parent();
            }
        }
        chain
    }

    /// Whether text in this locale runs right to left, by its script if
    /// the tag names one and by its language otherwise (Arabic, Hebrew,
    /// Persian, Urdu and their relatives). An interface uses this to
    /// mirror its layout; ordering the characters within a line is text
    /// layout's job.
    #[must_use]
    pub fn is_right_to_left(&self) -> bool {
        match self.script() {
            Some(script) => matches!(script, "Arab" | "Hebr" | "Syrc" | "Thaa" | "Nkoo" | "Adlm"),
            None => matches!(
                self.language(),
                "ar" | "he" | "iw" | "fa" | "ur" | "yi" | "ps" | "sd" | "ug" | "dv" | "ckb"
            ),
        }
    }

    /// Whether the language is one where dotted and dotless i are
    /// separate letters (Turkish, Azerbaijani).
    #[must_use]
    pub fn has_dotless_i(&self) -> bool {
        matches!(self.language(), "tr" | "az")
    }

    /// The language's name for itself (`Türkçe`, `日本語`), for a language
    /// menu: each entry should be readable by the people who would pick
    /// it, whatever language the menu is currently in. The variants a
    /// menu usually offers side by side are told apart (Simplified and
    /// Traditional Chinese, Brazilian and European Portuguese). `None`
    /// for a language this table does not know.
    #[must_use]
    pub fn native_name(&self) -> Option<&'static str> {
        Some(match (self.language(), self.script(), self.region()) {
            ("zh", Some("Hant"), _) | ("zh", None, Some("TW" | "HK" | "MO")) => "繁體中文",
            ("zh", Some("Hans"), _) | ("zh", None, Some("CN" | "SG")) => "简体中文",
            ("zh", ..) => "中文",
            ("pt", _, Some("BR")) => "Português (Brasil)",
            ("pt", _, Some("PT")) => "Português (Portugal)",
            ("es", _, Some("419")) => "Español (Latinoamérica)",
            ("es", _, Some("MX")) => "Español (México)",
            ("en", _, Some("GB")) => "English (UK)",
            ("en", _, Some("US")) => "English (US)",
            ("fr", _, Some("CA")) => "Français (Canada)",
            ("ar", ..) => "العربية",
            ("az", ..) => "Azərbaycan",
            ("bg", ..) => "Български",
            ("bn", ..) => "বাংলা",
            ("ca", ..) => "Català",
            ("cs", ..) => "Čeština",
            ("da", ..) => "Dansk",
            ("de", ..) => "Deutsch",
            ("el", ..) => "Ελληνικά",
            ("en", ..) => "English",
            ("es", ..) => "Español",
            ("et", ..) => "Eesti",
            ("fa", ..) => "فارسی",
            ("fi", ..) => "Suomi",
            ("fr", ..) => "Français",
            ("he" | "iw", ..) => "עברית",
            ("hi", ..) => "हिन्दी",
            ("hr", ..) => "Hrvatski",
            ("hu", ..) => "Magyar",
            ("id", ..) => "Indonesia",
            ("it", ..) => "Italiano",
            ("ja", ..) => "日本語",
            ("ko", ..) => "한국어",
            ("lt", ..) => "Lietuvių",
            ("lv", ..) => "Latviešu",
            ("ms", ..) => "Melayu",
            ("nb", ..) => "Norsk bokmål",
            ("nl", ..) => "Nederlands",
            ("no", ..) => "Norsk",
            ("pl", ..) => "Polski",
            ("pt", ..) => "Português",
            ("ro", ..) => "Română",
            ("ru", ..) => "Русский",
            ("sk", ..) => "Slovenčina",
            ("sl", ..) => "Slovenščina",
            ("sr", ..) => "Српски",
            ("sv", ..) => "Svenska",
            ("th", ..) => "ไทย",
            ("tr", ..) => "Türkçe",
            ("uk", ..) => "Українська",
            ("vi", ..) => "Tiếng Việt",
            _ => return None,
        })
    }
}

impl fmt::Display for Locale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.language())?;
        if let Some(script) = self.script() {
            write!(f, "-{script}")?;
        }
        if let Some(region) = self.region() {
            write!(f, "-{region}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Locale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Locale({self})")
    }
}

impl core::str::FromStr for Locale {
    type Err = L10nError;

    fn from_str(tag: &str) -> Result<Self, Self::Err> {
        Self::parse(tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_only_locale_has_no_script_or_region() {
        let code = std::hint::black_box(*b"tr");
        let built = Locale::from_language(code);
        assert_eq!(built.language(), "tr");
        assert_eq!(built.script(), None);
        assert_eq!(built.region(), None);
        assert_eq!(built, Locale::parse("tr").expect("a valid tag"));
    }

    fn locale(tag: &str) -> Locale {
        Locale::parse(tag).expect("a valid tag")
    }

    #[test]
    fn tags_parse_in_any_spelling_and_print_canonically() {
        for (given, canonical) in [
            ("en", "en"),
            ("TR_tr", "tr-TR"),
            ("pt-br", "pt-BR"),
            ("zh_hant_tw", "zh-Hant-TW"),
            ("ZH-HANS", "zh-Hans"),
            ("es-419", "es-419"),
            ("fil", "fil"),
            ("de-DE-1996", "de-DE"),
            (" ja-JP ", "ja-JP"),
        ] {
            assert_eq!(locale(given).to_string(), canonical);
        }
        let traditional = locale("zh-Hant-TW");
        assert_eq!(
            (
                traditional.language(),
                traditional.script(),
                traditional.region()
            ),
            ("zh", Some("Hant"), Some("TW"))
        );
        assert_eq!(locale("en"), Locale::EN);
        for bad in [
            "",
            "e",
            "engl",
            "12",
            "en--US",
            "en-!!",
            "tr-TR-toolongsubtag",
        ] {
            assert!(Locale::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn fallback_chains_walk_from_specific_to_general() {
        let chain = |tag: &str, fallback: &str| -> Vec<String> {
            locale(tag)
                .chain(&locale(fallback))
                .iter()
                .map(Locale::to_string)
                .collect()
        };
        assert_eq!(chain("tr-TR", "en"), ["tr-TR", "tr", "en"]);
        assert_eq!(
            chain("zh-Hant-TW", "en-US"),
            ["zh-Hant-TW", "zh-Hant", "zh", "en-US", "en"]
        );
        assert_eq!(chain("en-GB", "en"), ["en-GB", "en"]);
        assert_eq!(chain("en", "en"), ["en"]);
        assert!(locale("tr-TR").has_dotless_i() && !locale("de").has_dotless_i());
        assert!(locale("ar-EG").is_right_to_left() && locale("he").is_right_to_left());
        assert!(!locale("tr").is_right_to_left());
        // The script decides when the tag names one.
        assert!(locale("ku-Arab").is_right_to_left() && !locale("az-Latn").is_right_to_left());
        assert!(!locale("ur-Latn").is_right_to_left());
        let names: Vec<Option<&str>> = [
            "tr-TR", "ja", "zh-Hans", "zh-TW", "pt-BR", "pt", "ar", "tlh", "zh", "zh-CN",
        ]
        .iter()
        .map(|tag| locale(tag).native_name())
        .collect();
        assert_eq!(
            names,
            [
                Some("Türkçe"),
                Some("日本語"),
                Some("简体中文"),
                Some("繁體中文"),
                Some("Português (Brasil)"),
                Some("Português"),
                Some("العربية"),
                None,
                Some("中文"),
                Some("简体中文")
            ]
        );
    }
}
