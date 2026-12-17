//! Behaviour tables and corner cases of the public surface: per-language
//! list joints, native names, number conventions, message edge cases and
//! catalogue bookkeeping.
#![allow(clippy::expect_used)]

use renew_l10n::{
    Arg, L10nError, ListStyle, Locale, Localizer, Message, Number, Pseudo, format_compact_number,
    format_decimal, format_integer, format_list, format_number, format_percent,
};

fn locale(tag: &str) -> Locale {
    Locale::parse(tag).expect("a valid tag")
}

const NATIVE_NAMES: &[(&str, &str)] = &[
    ("zh", "中文"),
    ("pt-BR", "Português (Brasil)"),
    ("pt-PT", "Português (Portugal)"),
    ("es-419", "Español (Latinoamérica)"),
    ("es-MX", "Español (México)"),
    ("en-GB", "English (UK)"),
    ("en-US", "English (US)"),
    ("fr-CA", "Français (Canada)"),
    ("ar", "العربية"),
    ("az", "Azərbaycan"),
    ("bg", "Български"),
    ("bn", "বাংলা"),
    ("ca", "Català"),
    ("cs", "Čeština"),
    ("da", "Dansk"),
    ("de", "Deutsch"),
    ("el", "Ελληνικά"),
    ("en", "English"),
    ("es", "Español"),
    ("et", "Eesti"),
    ("fa", "فارسی"),
    ("fi", "Suomi"),
    ("fr", "Français"),
    ("hi", "हिन्दी"),
    ("hr", "Hrvatski"),
    ("hu", "Magyar"),
    ("id", "Indonesia"),
    ("it", "Italiano"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("lt", "Lietuvių"),
    ("lv", "Latviešu"),
    ("ms", "Melayu"),
    ("nb", "Norsk bokmål"),
    ("nl", "Nederlands"),
    ("no", "Norsk"),
    ("pl", "Polski"),
    ("pt", "Português"),
    ("ro", "Română"),
    ("ru", "Русский"),
    ("sk", "Slovenčina"),
    ("sl", "Slovenščina"),
    ("sr", "Српски"),
    ("sv", "Svenska"),
    ("th", "ไทย"),
    ("tr", "Türkçe"),
    ("uk", "Українська"),
    ("vi", "Tiếng Việt"),
    ("he", "עברית"),
    ("iw", "עברית"),
    ("zh-Hant", "繁體中文"),
    ("zh-TW", "繁體中文"),
    ("zh-HK", "繁體中文"),
    ("zh-MO", "繁體中文"),
    ("zh-Hans", "简体中文"),
    ("zh-CN", "简体中文"),
    ("zh-SG", "简体中文"),
    ("zh", "中文"),
    ("zh-JP", "中文"),
];

const LISTS: &[(&str, ListStyle, &str, &str, &str)] = &[
    ("tr", ListStyle::And, ", ", " ve ", " ve "),
    ("tr", ListStyle::Or, ", ", " veya ", " veya "),
    ("az", ListStyle::And, ", ", " və ", " və "),
    ("az", ListStyle::Or, ", ", ", yaxud ", " yaxud "),
    ("de", ListStyle::And, ", ", " und ", " und "),
    ("de", ListStyle::Or, ", ", " oder ", " oder "),
    ("fr", ListStyle::And, ", ", " et ", " et "),
    ("es", ListStyle::And, ", ", " y ", " y "),
    ("it", ListStyle::And, ", ", " e ", " e "),
    ("pt", ListStyle::And, ", ", " e ", " e "),
    ("es", ListStyle::Or, ", ", " o ", " o "),
    ("it", ListStyle::Or, ", ", " o ", " o "),
    ("fr", ListStyle::Or, ", ", " ou ", " ou "),
    ("pt", ListStyle::Or, ", ", " ou ", " ou "),
    ("ru", ListStyle::And, ", ", " и ", " и "),
    ("ru", ListStyle::Or, ", ", " или ", " или "),
    ("uk", ListStyle::And, ", ", " і ", " і "),
    ("uk", ListStyle::Or, ", ", " або ", " або "),
    ("pl", ListStyle::And, ", ", " i ", " i "),
    ("pl", ListStyle::Or, ", ", " lub ", " lub "),
    ("cs", ListStyle::And, ", ", " a\u{a0}", " a\u{a0}"),
    ("sk", ListStyle::And, ", ", " a ", " a\u{a0}"),
    ("cs", ListStyle::Or, ", ", " nebo ", " nebo "),
    ("sk", ListStyle::Or, ", ", " alebo ", " alebo "),
    ("hu", ListStyle::And, ", ", " és ", " és "),
    ("hu", ListStyle::Or, ", ", " vagy ", " vagy "),
    ("el", ListStyle::And, ", ", " και ", " και "),
    ("el", ListStyle::Or, ", ", " ή ", " ή "),
    ("ro", ListStyle::And, ", ", " și ", " și "),
    ("ro", ListStyle::Or, ", ", " sau ", " sau "),
    ("fi", ListStyle::And, ", ", " ja ", " ja "),
    ("fi", ListStyle::Or, ", ", " tai ", " tai "),
    ("nl", ListStyle::And, ", ", " en ", " en "),
    ("nl", ListStyle::Or, ", ", " of ", " of "),
    ("sv", ListStyle::And, ", ", " och ", " och "),
    ("da", ListStyle::And, ", ", " og ", " og "),
    ("nb", ListStyle::And, ", ", " og ", " og "),
    ("nn", ListStyle::And, ", ", " og ", " og "),
    ("no", ListStyle::And, ", ", " og ", " og "),
    ("sv", ListStyle::Or, ", ", " eller ", " eller "),
    ("da", ListStyle::Or, ", ", " eller ", " eller "),
    ("nb", ListStyle::Or, ", ", " eller ", " eller "),
    ("nn", ListStyle::Or, ", ", " eller ", " eller "),
    ("no", ListStyle::Or, ", ", " eller ", " eller "),
    ("ja", ListStyle::And, "、", "、", "、"),
    ("ja", ListStyle::Or, "、", "、または", "または"),
    ("ko", ListStyle::And, ", ", " 및 ", " 및 "),
    ("ko", ListStyle::Or, ", ", " 또는 ", " 또는 "),
    ("zh", ListStyle::And, "、", "和", "和"),
    ("zh", ListStyle::Or, "、", "或", "或"),
    ("ar", ListStyle::And, " و", " و", " و"),
    ("ar", ListStyle::Or, " أو ", " أو ", " أو "),
    ("he", ListStyle::And, ", ", " ו", " ו"),
    ("iw", ListStyle::And, ", ", " ו", " ו"),
    ("he", ListStyle::Or, ", ", " או ", " או "),
    ("iw", ListStyle::Or, ", ", " או ", " או "),
];

#[test]
fn native_names_cover_every_listed_language() {
    for (tag, name) in NATIVE_NAMES {
        assert_eq!(locale(tag).native_name(), Some(*name), "{tag}");
    }
    assert_eq!(locale("xx").native_name(), None);
}

#[test]
fn lists_use_each_languages_joints() {
    for (tag, style, between, last, pair) in LISTS {
        let lang = locale(tag);
        let mut three = String::new();
        format_list(&lang, &["A", "B", "C"], *style, &mut three);
        assert_eq!(three, format!("A{between}B{last}C"), "{tag} {style:?}");
        let mut two = String::new();
        format_list(&lang, &["A", "B"], *style, &mut two);
        assert_eq!(two, format!("A{pair}B"), "{tag} {style:?}");
    }
}

#[test]
fn locale_debug_display_and_from_str_agree() {
    let parsed: Locale = "pt_br".parse().expect("parses");
    assert_eq!(parsed, locale("pt-BR"));
    assert_eq!(format!("{parsed:?}"), "Locale(pt-BR)");
    assert_eq!(format!("{parsed}"), "pt-BR");
    assert!("not a tag!".parse::<Locale>().is_err());
}

#[test]
fn swiss_and_slovene_number_conventions() {
    let render = |tag: &str| {
        let mut out = String::new();
        format_decimal(&locale(tag), 1_234_567.5, 1, 1, &mut out);
        out
    };
    assert_eq!(render("de-CH"), "1'234'567.5");
    assert_eq!(render("it-CH"), "1'234'567.5");
    assert_eq!(render("fr-CH"), "1'234'567,5");
    let mut out = String::new();
    format_integer(&locale("sl"), 1234, &mut out);
    assert_eq!(out, "1234");
    out.clear();
    format_integer(&locale("sl"), 12345, &mut out);
    assert_eq!(out, "12.345");
    out.clear();
    format_percent(&locale("sl"), 0.5, 0, &mut out);
    assert_eq!(out, "50\u{a0}%");
}

#[test]
fn argument_conversions_keep_their_values() {
    assert_eq!(Number::from(7_usize), Number::Int(7));
    assert_eq!(Number::from(usize::MAX), Number::Int(i64::MAX));
    assert_eq!(Number::from(1.5_f32), Number::Float(1.5));
    let owned = String::from("abc");
    assert_eq!(Arg::from(&owned), Arg::Text("abc"));
    assert_eq!(Arg::from(3_u8), Arg::Int(3));
    assert_eq!(Arg::from(2.5_f64), Arg::Float(2.5));
}

#[test]
fn error_messages_and_sources() {
    use std::error::Error;
    let tag = Locale::parse("!!").expect_err("refused");
    assert_eq!(tag.to_string(), "\"!!\" is not a locale tag");
    assert!(tag.source().is_none());
    let message = Message::parse("{").expect_err("refused");
    assert!(
        message
            .to_string()
            .starts_with("malformed message at byte 1: ")
    );
    let mut text = Localizer::new(Locale::EN);
    let csv = text
        .load_csv(b"key,en\n\"unterminated,x")
        .expect_err("refused");
    assert!(matches!(csv, L10nError::Csv(_)));
    assert!(csv.to_string().starts_with("string table: "));
    assert!(csv.source().is_some());
    let json = text
        .load_json(Locale::EN, b"{\"a\": ")
        .expect_err("refused");
    assert!(matches!(json, L10nError::Json(_)));
    assert!(json.to_string().starts_with("string table: "));
    assert!(json.source().is_some());
    let shape = text.load_json(Locale::EN, b"[1]").expect_err("refused");
    assert_eq!(
        shape.to_string(),
        "string table: a string table must be a JSON object"
    );
    assert!(shape.source().is_none());
}

#[test]
fn switching_to_the_same_setting_changes_nothing() {
    let mut text = Localizer::new(Locale::EN);
    text.set_locale(locale("tr"));
    assert_eq!(text.locale(), locale("tr"));
    assert_eq!(text.fallback(), Locale::EN);
    let seen = text.revision();
    text.set_locale(locale("tr"));
    assert_eq!(text.revision(), seen);
    text.set_pseudo(Some(Pseudo::default()));
    let seen = text.revision();
    text.set_pseudo(Some(Pseudo::default()));
    assert_eq!(text.revision(), seen);
}

#[test]
fn counting_texts_per_locale() {
    let mut text = Localizer::new(Locale::EN);
    assert!(text.is_empty());
    assert_eq!(text.len(&Locale::EN), 0);
    text.insert(Locale::EN, "a", "A").expect("valid");
    text.insert(Locale::EN, "b", "B").expect("valid");
    assert!(!text.is_empty());
    assert_eq!(text.len(&Locale::EN), 2);
    assert_eq!(text.len(&locale("tr")), 0);
}

#[test]
fn multi_locale_json_rejects_a_non_object_document() {
    let mut text = Localizer::new(Locale::EN);
    let error = text.load_json_locales(b"[]").expect_err("refused");
    assert_eq!(
        error,
        L10nError::InvalidTable {
            reason: "the document is not an object"
        }
    );
    let summary = text
        .load_json_locales(b"{\"en\": {\"a\": {\"b\": \"x\"}}, \"tr\": {\"a\": \"y\"}}")
        .expect("loads");
    assert_eq!(summary.added, 2);
    assert_eq!(text.text("a.b"), "x");
}

#[test]
fn message_edge_cases() {
    let render = |pattern: &str, args: &[(&str, Arg<'_>)]| {
        Message::parse(pattern)
            .expect("valid")
            .format_to_string(&Locale::EN, args)
    };
    // A number argument that is not a number prints as it is.
    assert_eq!(render("{n, number}", &[("n", "abc".into())]), "abc");
    // Text spelling a number is formatted as that number.
    assert_eq!(render("{n, number}", &[("n", " 1234 ".into())]), "1,234");
    assert_eq!(render("{n, number}", &[("n", "1234.5".into())]), "1,234.5");
    assert_eq!(render("{n, number}", &[("n", "inf".into())]), "inf");
    assert_eq!(
        render("{n, number, integer}", &[("n", 1234.into())]),
        "1,234"
    );
    assert_eq!(render("{n, number, integer}", &[("n", 2.7.into())]), "3");
    // A plural over something that is not a number uses the general form.
    assert_eq!(
        render(
            "{n, plural, one {# one} other {# many}}",
            &[("n", "x".into())]
        ),
        "# many"
    );
    assert_eq!(
        render("{n, plural, one {# one} other {# many}}", &[]),
        "# many"
    );
    // An exact form matches a float with that value.
    assert_eq!(
        render(
            "{n, plural, =1 {exactly one} other {#}}",
            &[("n", 1.0.into())]
        ),
        "exactly one"
    );
    // Ordinals of a fractional number are always the general form.
    assert_eq!(
        render(
            "{n, selectordinal, one {#st} other {#th}}",
            &[("n", 1.5.into())]
        ),
        "1.5th"
    );
    // Selecting on a number spells it.
    assert_eq!(
        render(
            "{n, select, 1 {one} 1.5 {one and a half} other {many}}",
            &[("n", 1.into())]
        ),
        "one"
    );
    assert_eq!(
        render(
            "{n, select, 1 {one} 1.5 {one and a half} other {many}}",
            &[("n", 1.5.into())]
        ),
        "one and a half"
    );
    assert_eq!(render("{n, select, 1 {one} other {many}}", &[]), "many");
    // Literals.
    assert_eq!(Message::literal("").source(), "");
    assert_eq!(
        Message::literal("{x}").format_to_string(&Locale::EN, &[]),
        "{x}"
    );
    assert_eq!(Message::parse("a {b}").expect("valid").source(), "a {b}");
}

#[test]
fn malformed_plural_and_select_forms() {
    let reason = |pattern: &str| match Message::parse(pattern) {
        Err(L10nError::InvalidMessage { reason, .. }) => reason,
        _ => "parsed",
    };
    assert_eq!(
        reason("{n, plural, offset:x other {#}}"),
        "the plural offset is not a whole number"
    );
    assert_eq!(
        reason("{n, plural, one {a} one {b} other {c}}"),
        "a plural category is given twice"
    );
    assert_eq!(reason("{g, select, {x}}"), "a choice has no keyword");
    assert_eq!(
        reason("{g, select, a {x} a {y} other {z}}"),
        "a choice is given twice"
    );
}

#[test]
fn compact_and_number_formatting_of_floats() {
    let mut out = String::new();
    format_compact_number(&Locale::EN, Number::Float(1500.0), &mut out);
    assert_eq!(out, "1.5K");
    out.clear();
    format_number(&Locale::EN, Number::Float(0.5), &mut out);
    assert_eq!(out, "0.5");
}
