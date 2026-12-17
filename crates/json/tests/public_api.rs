//! The owned tree, the typed cursor, the writer and the relaxed reader,
//! through their public surface: what each answers for the values and
//! the mistakes a configuration file actually contains.

#![allow(clippy::unwrap_used)]

use renew_json::access::{AccessError, AccessErrorKind, Cursor};
use renew_json::relaxed::RelaxedError;
use renew_json::tree::{KeyOrder, Number, Tree};
use renew_json::write::{
    Indent, WriteError, WriteOptions, Writer, is_number, write_f32, write_f64, write_str,
};
use renew_json::{Json, JsonErrorKind, Kind, MAX_DEPTH, MAX_NUMBER_LEN};

fn parse(text: &str) -> Tree {
    Tree::parse(text.as_bytes()).unwrap()
}

#[test]
fn a_tree_reports_its_kind_and_size() {
    let kinds = [
        (Tree::Null, Kind::Null),
        (Tree::from(true), Kind::Bool),
        (Tree::from(1_u8), Kind::Number),
        (Tree::from("x"), Kind::String),
        (Tree::array(), Kind::Array),
        (Tree::object(), Kind::Object),
    ];
    for (tree, kind) in kinds {
        assert_eq!(tree.kind(), kind);
    }
    let list = parse("[1, 2, 3]");
    assert_eq!((list.len(), list.is_empty()), (3, false));
    assert_eq!(list.index(2).and_then(Tree::as_u64), Some(2 + 1));
    assert!(list.index(3).is_none());
    assert_eq!(list.elements().len(), 3);
    assert_eq!(list.members(), []);
    let object = parse(r#"{"a": 1, "b": 2}"#);
    assert_eq!(object.len(), 2);
    assert_eq!(object.members().len(), 2);
    assert_eq!(object.elements(), []);
    assert!(object.index(0).is_none());
    // A scalar holds nothing.
    assert_eq!((Tree::from(5_u8).len(), Tree::Null.is_empty()), (0, true));
    assert!(Tree::from(5_u8).get("a").is_none());
    assert!(Tree::from(5_u8).get_mut("a").is_none());
    assert!(Tree::from(5_u8).remove("a").is_none());
}

#[test]
fn scalar_accessors_answer_only_for_their_own_kind() {
    assert_eq!(Tree::from(true).as_bool(), Some(true));
    assert_eq!(Tree::from(1_u8).as_bool(), None);
    assert_eq!(Tree::from("x").as_str(), Some("x"));
    assert_eq!(Tree::Null.as_str(), None);
    assert_eq!(Tree::from("x").as_u64(), None);
    assert_eq!(Tree::from(7_i32).as_u64(), Some(7));
    assert_eq!(Tree::from(-7_i32).as_u64(), None);
    assert_eq!(Tree::from(-7_i32).as_i64(), Some(-7));
    assert_eq!(Tree::from(u64::MAX).as_i64(), None);
    assert_eq!(Tree::from(7_u8).as_i64(), Some(7));
    assert_eq!(Tree::Null.as_i64(), None);
    assert_eq!(Tree::from(2.5_f64).as_f64(), Some(2.5));
    assert_eq!(Tree::from(7_u8).as_f64(), Some(7.0));
    assert_eq!(Tree::from(-7_i8).as_f64(), Some(-7.0));
    assert_eq!(Tree::from("7").as_f64(), None);
}

#[test]
fn values_are_taken_out_of_a_tree_by_kind() {
    let mut tree = parse(r#"{"a": [1, 2]}"#);
    assert_eq!(tree.get_mut("a").map(Tree::take), Some(parse("[1, 2]")));
    assert!(tree.get("a").is_some_and(Tree::is_null));
    assert_eq!(parse(r#"{"k": 1}"#).into_members().map(|m| m.len()), Ok(1));
    assert_eq!(parse("[1]").into_members(), Err(parse("[1]")));
    assert_eq!(parse("[1, 2]").into_elements().map(|e| e.len()), Ok(2));
    assert_eq!(parse("{}").into_elements(), Err(parse("{}")));
    assert_eq!(parse(r#""s""#).into_string(), Ok("s".to_owned()));
    assert_eq!(parse("1").into_string(), Err(parse("1")));
}

#[test]
fn building_replaces_what_is_not_the_right_container() {
    let mut tree = Tree::from(1_u8);
    tree.set("k", 2_u8);
    assert_eq!(tree.to_compact(), r#"{"k":2}"#);
    let mut tree = Tree::from(1_u8);
    tree.push(2_u8);
    assert_eq!(tree.to_compact(), "[2]");
    // Setting an existing name replaces the last member of it.
    let mut tree = parse(r#"{"a": 1}"#);
    tree.set("a", 9_u8);
    assert_eq!(tree.to_compact(), r#"{"a":9}"#);
    assert_eq!(tree.remove("a"), Some(Tree::from(9_u8)));
    assert!(tree.is_empty());
}

#[test]
fn conversions_into_a_tree_keep_the_value() {
    let owned = String::from("owned");
    assert_eq!(Tree::from(&owned), Tree::String("owned".to_owned()));
    assert_eq!(Tree::from(owned), Tree::String("owned".to_owned()));
    assert_eq!(Tree::from(12_usize), Tree::Number(Number::UInt(12)));
    assert_eq!(Tree::from(-12_i16), Tree::Number(Number::Int(-12)));
    assert_eq!(Tree::from(f32::NAN), Tree::Null);
    assert_eq!(Tree::from(f64::INFINITY), Tree::Null);
    assert_eq!(Tree::from(None::<u8>), Tree::Null);
    assert_eq!(Tree::from(Some(3_u8)), Tree::from(3_u8));
}

#[test]
fn a_tree_compares_member_names_and_clones_deeply() {
    let a = parse(r#"{"x": 1}"#);
    assert_ne!(a, parse(r#"{"y": 1}"#));
    assert_ne!(a, parse(r#"{"x": 2}"#));
    assert_eq!(a, a.clone());
    let nested = parse(r#"{"x": [1, {"y": null}]}"#);
    assert_eq!(nested.clone(), nested);
}

#[test]
fn a_big_negative_whole_number_is_kept_as_a_float() {
    let tree = parse("[-9223372036854775809, -0]");
    assert_eq!(
        tree.elements()[0],
        Tree::Number(Number::Float(-9_223_372_036_854_775_809.0))
    );
    assert_eq!(
        tree.elements()[1].as_f64().map(f64::is_sign_negative),
        Some(true)
    );
}

#[test]
fn text_the_writer_refuses_becomes_null() {
    let mut deep = Tree::Null;
    for _ in 0..=MAX_DEPTH {
        deep = Tree::Array(vec![deep]);
    }
    assert_eq!(deep.to_compact(), "null");
    assert_eq!(deep.to_pretty(), "null\n");
    let nan = Tree::Array(vec![Tree::Number(Number::Float(f64::NAN))]);
    assert_eq!(nan.to_compact(), "null");
    let mut text = String::new();
    assert_eq!(
        nan.write(&mut text, WriteOptions::COMPACT, KeyOrder::Inserted),
        Err(WriteError::NumberNotFinite)
    );
}

#[test]
fn sorted_output_writes_only_the_last_of_a_repeated_name() {
    let tree = Tree::Object(vec![
        ("b".to_owned(), Tree::from(1_u8)),
        ("a".to_owned(), Tree::from(2_u8)),
        ("b".to_owned(), Tree::from(3_u8)),
    ]);
    assert_eq!(tree.to_compact(), r#"{"a":2,"b":3}"#);
    let mut text = String::new();
    tree.write(&mut text, WriteOptions::COMPACT, KeyOrder::Inserted)
        .unwrap();
    assert_eq!(text, r#"{"b":1,"a":2,"b":3}"#);
}

#[test]
fn relaxed_text_is_read_and_its_refusals_are_described() {
    let tree = Tree::parse_relaxed(b"{ // note\n \"a\": [1, 2,], /* c */ }").unwrap();
    assert_eq!(tree.to_compact(), r#"{"a":[1,2]}"#);

    let open = Tree::parse_relaxed(b"[1] /* never closed").unwrap_err();
    assert_eq!(open, RelaxedError::UnterminatedComment { at: 4 });
    assert_eq!(
        open.to_string(),
        "the comment opened at byte 4 is never closed"
    );

    let bad = Tree::parse_relaxed(b"{\"a\" 1}").unwrap_err();
    assert!(matches!(bad, RelaxedError::Json(_)));
    let inner = Tree::parse(b"{\"a\" 1}").unwrap_err();
    assert_eq!(bad.to_string(), inner.to_string());
    assert_eq!(RelaxedError::from(inner.clone()), RelaxedError::Json(inner));
}

#[test]
fn a_pointer_keeps_a_tilde_that_escapes_nothing() {
    let tree = parse(r#"{"a~b": 1, "c~": 2, "d/e": 3, "f~g": 4}"#);
    assert_eq!(tree.pointer("/a~b").and_then(Tree::as_u64), Some(1));
    assert_eq!(tree.pointer("/c~").and_then(Tree::as_u64), Some(2));
    assert_eq!(tree.pointer("/d~1e").and_then(Tree::as_u64), Some(3));
    assert_eq!(tree.pointer("/f~0g").and_then(Tree::as_u64), Some(4));
    assert!(tree.pointer("/a~b/x").is_none());
    let mut tree = tree;
    assert!(tree.pointer_mut("/a~b/x").is_none());
    assert_eq!(
        tree.pointer_mut("/f~0g").map(Tree::take),
        Some(Tree::from(4_u8))
    );
}

fn doc() -> Json<'static> {
    Json::parse(
        br#"{"video": {"width": 1280, "big": 5000000000, "ratio": 1.5, "mode": "windowed",
              "on": true, "gap": null, "list": [1, 2]}, "name": "x", "n": 3}"#,
    )
    .unwrap()
}

#[test]
fn a_cursor_names_the_value_it_stands_on() {
    let doc = doc();
    let root = Cursor::root(doc.root());
    assert_eq!(root.path(), "");
    assert_eq!(root.kind(), Kind::Object);
    let video = root.field("video").unwrap();
    assert_eq!(video.value().kind(), Kind::Object);
    assert_eq!(
        video.opt("on").map(|c| c.path().to_owned()).as_deref(),
        Some("/video/on")
    );
    assert!(video.opt("gap").is_none());
    assert_eq!(video.field("on").and_then(|c| c.bool()), Ok(true));
    assert_eq!(video.field("big").and_then(|c| c.u64()), Ok(5_000_000_000));
    assert_eq!(video.field("big").and_then(|c| c.i64()), Ok(5_000_000_000));
    assert_eq!(video.field("ratio").and_then(|c| c.f64()), Ok(1.5));
    assert_eq!(video.i64_or("big", 0), Ok(5_000_000_000));
    assert_eq!(video.i64_or("none", -4), Ok(-4));
    assert_eq!(video.f32_or("ratio", 0.0), Ok(1.5));
    assert_eq!(video.f32_or("none", 2.5), Ok(2.5));
    assert_eq!(video.f64_or("ratio", 0.0), Ok(1.5));
    assert_eq!(video.f64_or("gap", 7.0), Ok(7.0));
    assert_eq!(video.string_or("mode", "x").as_deref(), Ok("windowed"));
    assert_eq!(video.bool_or("on", false), Ok(true));
    assert_eq!(video.u32_or("width", 0), Ok(1280));
}

#[test]
fn a_cursor_refuses_the_wrong_kind_with_the_path() {
    let doc = doc();
    let root = Cursor::root(doc.root());
    let video = root.field("video").unwrap();
    let text = |error: AccessError| error.to_string();

    // The document itself has no path to print.
    let error = root.bool().unwrap_err();
    assert_eq!(
        text(error),
        "the document: expected a boolean, found an object"
    );
    assert_eq!(
        text(root.field("name").and_then(|c| c.bool()).unwrap_err()),
        "/name: expected a boolean, found a string"
    );
    assert_eq!(
        text(video.field("mode").and_then(|c| c.f64()).unwrap_err()),
        "/video/mode: expected a number, found a string"
    );
    assert_eq!(
        text(video.field("mode").and_then(|c| c.f32()).unwrap_err()),
        "/video/mode: expected a number, found a string"
    );
    assert_eq!(
        text(video.field("width").and_then(|c| c.string()).unwrap_err()),
        "/video/width: expected a string, found a number"
    );
    assert_eq!(
        text(video.field("width").and_then(|c| c.items()).unwrap_err()),
        "/video/width: expected an array, found a number"
    );
    assert_eq!(
        text(video.field("list").and_then(|c| c.members()).unwrap_err()),
        "/video/list: expected an object, found an array"
    );
    assert_eq!(
        text(video.field("mode").and_then(|c| c.i64()).unwrap_err()),
        "/video/mode: expected a number, found a string"
    );
    assert_eq!(
        text(video.field("mode").and_then(|c| c.u64()).unwrap_err()),
        "/video/mode: expected a number, found a string"
    );
}

#[test]
fn a_cursor_reports_numbers_outside_what_was_asked() {
    let doc = doc();
    let root = Cursor::root(doc.root());
    let video = root.field("video").unwrap();
    let big = video.field("big").unwrap();

    let error = big.i32().unwrap_err();
    assert_eq!(
        error.kind,
        AccessErrorKind::OutOfRange {
            allowed: "-2147483648 to 2147483647".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "/video/big: out of range, allowed is -2147483648 to 2147483647"
    );
    assert_eq!(
        big.i64_in(0, 10).unwrap_err().to_string(),
        "/video/big: out of range, allowed is 0 to 10"
    );
    assert_eq!(big.i64_in(0, 5_000_000_000), Ok(5_000_000_000));
    let ratio = video.field("ratio").unwrap();
    assert_eq!(ratio.f64_in(1.0, 2.0), Ok(1.5));
    assert_eq!(
        ratio.f64_in(2.0, 3.0).unwrap_err().to_string(),
        "/video/ratio: out of range, allowed is 2 to 3"
    );
    assert_eq!(
        text_of(video.field("mode").and_then(|c| c.str_in(&["a", "b"]))),
        "/video/mode: must be one of a, b"
    );
    let fraction = ratio.u32().unwrap_err();
    assert!(matches!(
        fraction.kind,
        AccessErrorKind::Json(JsonErrorKind::FractionalInteger)
    ));
    assert!(fraction.to_string().starts_with("/video/ratio: "));
}

fn text_of(result: Result<usize, AccessError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn a_missing_member_is_named_at_its_own_path() {
    let doc = doc();
    let root = Cursor::root(doc.root());
    assert_eq!(
        root.field("video")
            .and_then(|c| c.field("nothing"))
            .unwrap_err()
            .to_string(),
        "/video/nothing: missing"
    );
    let items = root.at("/video/list").and_then(|c| c.items()).unwrap();
    let paths: Vec<&str> = items.iter().map(Cursor::path).collect();
    assert_eq!(paths, ["/video/list/0", "/video/list/1"]);
}

#[test]
fn the_writer_reports_every_misuse_in_words() {
    let cases = [
        (
            WriteError::KeyOutsideObject,
            "a key was written outside an object",
        ),
        (
            WriteError::ValueWithoutKey,
            "a value was written in an object without a key",
        ),
        (
            WriteError::KeyWithoutValue,
            "a key was written and given no value",
        ),
        (
            WriteError::MismatchedEnd,
            "a container was closed that was not open",
        ),
        (
            WriteError::TooDeep { limit: 64 },
            "containers are nested deeper than 64",
        ),
        (WriteError::NumberNotFinite, "a number is NaN or infinite"),
        (WriteError::InvalidNumber, "the text is not a JSON number"),
        (WriteError::Incomplete, "the document is not complete"),
        (
            WriteError::RootAlreadyWritten,
            "the document already has its one value",
        ),
    ];
    for (error, words) in cases {
        assert_eq!(error.to_string(), words);
    }
}

#[test]
fn the_writer_rejects_values_where_they_do_not_belong() {
    let mut out = String::new();
    let mut writer = Writer::compact(&mut out);
    assert_eq!(writer.key("a"), Err(WriteError::KeyOutsideObject));
    assert_eq!(writer.end_object(), Err(WriteError::MismatchedEnd));
    assert_eq!(writer.end_array(), Err(WriteError::MismatchedEnd));
    writer.begin_array().unwrap();
    assert_eq!(writer.depth(), 1);
    assert_eq!(writer.key("a"), Err(WriteError::KeyOutsideObject));
    assert_eq!(writer.end_object(), Err(WriteError::MismatchedEnd));
    writer.end_array().unwrap();
    assert_eq!(writer.null(), Err(WriteError::RootAlreadyWritten));

    let mut out = String::new();
    let mut writer = Writer::compact(&mut out);
    writer.begin_object().unwrap();
    assert_eq!(writer.null(), Err(WriteError::ValueWithoutKey));
    writer.key("a").unwrap();
    assert_eq!(writer.key("b"), Err(WriteError::KeyWithoutValue));
    assert_eq!(writer.end_object(), Err(WriteError::KeyWithoutValue));
    writer.null().unwrap();
    assert_eq!(writer.finish(), Err(WriteError::Incomplete));
}

#[test]
fn the_writer_writes_floats_singles_and_raw_numbers() {
    let mut out = String::new();
    let mut writer = Writer::compact(&mut out);
    writer.begin_array().unwrap();
    writer.f32(0.1).unwrap();
    assert_eq!(writer.f32(f32::NAN), Err(WriteError::NumberNotFinite));
    assert_eq!(writer.f64(f64::INFINITY), Err(WriteError::NumberNotFinite));
    writer.f64(-1.5e300).unwrap();
    writer.raw_number("1e5").unwrap();
    assert_eq!(writer.raw_number("01"), Err(WriteError::InvalidNumber));
    writer.i64(-3).unwrap();
    writer.end_array().unwrap();
    writer.finish().unwrap();
    assert_eq!(out, "[0.1,-1.5e300,1e5,-3]");

    let mut out = String::new();
    assert_eq!(
        write_f32(&mut out, f32::INFINITY),
        Err(WriteError::NumberNotFinite)
    );
    assert_eq!(
        write_f64(&mut out, f64::NAN),
        Err(WriteError::NumberNotFinite)
    );
    assert_eq!(out, "");
    write_f32(&mut out, 16_777_216.0).unwrap();
    out.push(' ');
    write_f64(&mut out, 0.000_001).unwrap();
    out.push(' ');
    write_f64(&mut out, 1e-7).unwrap();
    out.push(' ');
    write_f64(&mut out, 0.0).unwrap();
    assert_eq!(out, "16777216.0 0.000001 1e-7 0.0");
}

#[test]
fn a_number_is_checked_against_json_grammar_and_length() {
    for good in ["0", "-0", "12", "1.5", "1e5", "1E+5", "1.5e-3"] {
        assert!(is_number(good), "{good}");
    }
    for bad in ["", "-", "01", "1.", ".5", "1e", "1e+", "+1", "1x", "0x1"] {
        assert!(!is_number(bad), "{bad}");
    }
    assert!(!is_number(&"1".repeat(MAX_NUMBER_LEN + 1)));
    assert!(is_number(&"1".repeat(MAX_NUMBER_LEN)));
}

#[test]
fn strings_are_escaped_as_json_requires() {
    let mut out = String::new();
    write_str(
        &mut out,
        "a\u{8}b\u{c}c\u{1}\u{7f}\u{2028}\"\\\n\r\té😀",
        false,
    );
    assert_eq!(
        out,
        "\"a\\bb\\fc\\u0001\\u007f\\u2028\\\"\\\\\\n\\r\\té😀\""
    );
    let mut out = String::new();
    write_str(&mut out, "é😀", true);
    assert_eq!(out, "\"\\u00e9\\ud83d\\ude00\"");
}

#[test]
fn a_parsed_value_is_rewritten_with_its_strings_re_escaped() {
    let doc = Json::parse(
        br#"{"plain": "abc", "esc\n": "line\nbreak \u00e9 \" \\ \/ \ud83d\ude00", "n": 1.50, "t": true, "z": null, "l": [false]}"#,
    )
    .unwrap();
    let mut out = String::new();
    let mut writer = Writer::compact(&mut out);
    writer.value(doc.root()).unwrap();
    writer.finish().unwrap();
    assert_eq!(
        out,
        "{\"plain\":\"abc\",\"esc\\n\":\"line\\nbreak é \\\" \\\\ / 😀\",\"n\":1.50,\"t\":true,\"z\":null,\"l\":[false]}"
    );

    let mut out = String::new();
    let options = WriteOptions {
        indent: Indent::Tab,
        ascii_only: true,
        trailing_newline: true,
    };
    let mut writer = Writer::new(&mut out, options);
    writer.value(doc.root()).unwrap();
    writer.finish().unwrap();
    assert!(out.is_ascii());
    assert!(out.contains("\\u00e9 \\\" \\\\ / \\ud83d\\ude00"));
    assert!(out.starts_with("{\n\t\"plain\": \"abc\""));
    assert!(out.ends_with("}\n"));
}

#[test]
fn a_parsed_subtree_too_deep_for_where_the_writer_stands_is_refused() {
    let doc = Json::parse(b"[[1]]").unwrap();
    let mut out = String::new();
    let mut writer = Writer::compact(&mut out);
    for _ in 0..MAX_DEPTH {
        writer.begin_array().unwrap();
    }
    assert_eq!(
        writer.value(doc.root()),
        Err(WriteError::TooDeep { limit: MAX_DEPTH })
    );
}
