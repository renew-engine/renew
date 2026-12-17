//! Reading and writing delimiter-separated tables.
//!
//! [`Reader`] walks a table held in memory one record at a time,
//! decoding each record into a scratch buffer it reuses; [`Table`] reads
//! the whole thing into one arena for random access; [`Writer`] produces
//! text that both of them, and any RFC 4180 reader, read back unchanged.
//!
//! # Contract
//!
//! - **Every byte string gets an answer**: records, or a [`CsvError`]
//!   naming the line (and the column where there is one). Nothing here
//!   panics, whatever the input.
//! - **Memory is bounded by the input.** The reader's scratch never
//!   holds more than one record, a record is never larger than the bytes
//!   it was read from, and [`Options::max_fields`] and
//!   [`Options::max_field_len`] put a wall in front of a degenerate one.
//! - **Strict by default.** A ragged row, a stray quote or invalid UTF-8
//!   is refused unless the caller asks for [`Mode::Tolerant`].
//! - **The crate never touches the filesystem.** It takes bytes and
//!   produces a `String`.
//! - **Typed parsing ignores regional settings**: `.` is the decimal
//!   separator on every machine.
//!
//! # Example
//!
//! ```
//! use renew_csv::{Options, Reader};
//!
//! let bytes = b"id,name,speed\n1,scout,4.5\n2,\"tank, heavy\",\n";
//! let mut reader = Reader::new(bytes, Options::default())?;
//! let (id, name, speed) = (
//!     reader.require_column("id")?,
//!     reader.require_column("name")?,
//!     reader.require_column("speed")?,
//! );
//! let mut total = 0.0;
//! while let Some(row) = reader.next_row()? {
//!     let _id: u32 = row.parse(id)?;
//!     let _name: &str = row.field(name)?;
//!     total += row.parse_or(speed, 1.0_f32)?;
//! }
//! assert_eq!(total, 5.5);
//! # Ok::<(), renew_csv::CsvError>(())
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod error;
mod field;
mod read;
mod write;

pub use error::CsvError;
pub use field::FromField;
pub use read::{Mode, Options, Reader, Repairs, Row, Table, Trim};
pub use write::{Quoting, Terminator, WriteOptions, Writer};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every record of `text`, as owned fields.
    fn rows(text: &str, options: Options) -> Result<Vec<Vec<String>>, CsvError> {
        let mut reader = Reader::new(text.as_bytes(), options)?;
        let mut all = Vec::new();
        while let Some(row) = reader.next_row()? {
            all.push(row.iter().map(str::to_owned).collect());
        }
        Ok(all)
    }

    const NO_HEADER: Options = Options::new().has_header(false);

    /// Arbitrary bytes, in every mode, give records or a refusal: never
    /// a panic, never a row that is not text. Tolerant mode refuses
    /// nothing at all, and what it reads the writer can write back.
    #[test]
    fn arbitrary_bytes_never_panic() {
        const ALPHABET: &[u8] = b",\"\n\r \t#;ab1\xFF\xC3\xA9\xE2";
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % 1024).unwrap()
        };
        let variants = [
            Options::new(),
            NO_HEADER.trim(Trim::All).comment("#"),
            Options::tsv().tolerant().skip_empty_lines(false),
            Options::semicolon()
                .tolerant()
                .trim(Trim::Fields)
                .quote(None),
            NO_HEADER.tolerant(),
        ];
        for _ in 0..3000 {
            let input: Vec<u8> = (0..next() % 40)
                .map(|_| ALPHABET[next() % ALPHABET.len()])
                .collect();
            for options in variants {
                let Ok(mut reader) = Reader::new(&input, options) else {
                    assert_eq!(
                        options.mode,
                        Mode::Strict,
                        "tolerant mode refused {input:?}"
                    );
                    continue;
                };
                let mut records: Vec<Vec<String>> = Vec::new();
                loop {
                    match reader.next_row() {
                        Ok(Some(row)) => records.push(row.iter().map(str::to_owned).collect()),
                        Ok(None) => break,
                        Err(error) => {
                            assert_eq!(options.mode, Mode::Strict, "{error} from {input:?}");
                            break;
                        }
                    }
                }
                if options.mode == Mode::Tolerant && options.quote.is_some() {
                    // Whatever was read survives a trip through the
                    // writer and a strict reader.
                    let mut writer = Writer::new(WriteOptions {
                        delimiter: options.delimiter,
                        ..WriteOptions::default()
                    });
                    for record in &records {
                        writer.row(record);
                    }
                    let strict = NO_HEADER.delimiter(options.delimiter).tolerant();
                    let back = rows(&writer.finish(), strict).expect("the writer's own output");
                    let kept: Vec<&Vec<String>> = records.iter().collect();
                    assert_eq!(back.iter().collect::<Vec<_>>(), kept, "{input:?}");
                }
            }
        }
    }

    #[test]
    fn quotes_escapes_and_embedded_newlines_survive() {
        let text = "a,\"b,1\",\"say \"\"hi\"\"\"\r\n\"multi\nline\",,\"\"\r\nlast,x,y";
        let all = rows(text, NO_HEADER).expect("well-formed input");
        assert_eq!(
            all,
            [
                vec!["a", "b,1", "say \"hi\""],
                vec!["multi\nline", "", ""],
                vec!["last", "x", "y"]
            ]
        );

        // The line a record is reported on counts the newline inside the
        // quoted field before it.
        let mut reader = Reader::new(text.as_bytes(), NO_HEADER).expect("options");
        let mut lines = Vec::new();
        let mut quoted = Vec::new();
        while let Some(row) = reader.next_row().expect("rows") {
            lines.push(row.line());
            quoted.push((row.was_quoted(0), row.was_quoted(1), row.was_quoted(2)));
        }
        assert_eq!(lines, [1, 2, 4]);
        assert_eq!(quoted[1], (true, false, true));
    }

    #[test]
    fn line_ends_blank_lines_comments_and_the_byte_order_mark() {
        let text = "\u{FEFF}# a comment\nk,v\r\n\r\na,1\rb,2\n# another\n\nc,3";
        let options = Options::new().comment("#");
        let mut reader = Reader::new(text.as_bytes(), options).expect("header");
        assert_eq!(reader.headers(), ["k", "v"]);
        assert_eq!(reader.column("v"), Some(1));
        assert_eq!(reader.column_ignore_case("K"), Some(0));
        assert!(matches!(
            reader.require_column("missing"),
            Err(CsvError::UnknownColumn { .. })
        ));
        let mut seen = Vec::new();
        while let Some(row) = reader.next_row().expect("rows") {
            seen.push((row.field(0).expect("k").to_owned(), row.record()));
        }
        assert_eq!(
            seen,
            [
                ("a".to_owned(), 1),
                ("b".to_owned(), 2),
                ("c".to_owned(), 3)
            ]
        );

        // A trailing delimiter is one more (empty) field; a blank line
        // kept on purpose is a record with one empty field.
        assert_eq!(rows("a,\n", NO_HEADER).expect("rows"), [vec!["a", ""]]);
        let kept = rows("a\n\nb\n", NO_HEADER.skip_empty_lines(false)).expect("rows");
        assert_eq!(kept, [vec!["a"], vec![""], vec!["b"]]);
    }

    #[test]
    fn strict_mode_names_what_it_refuses_and_tolerant_mode_reads_around_it() {
        let ragged = "a,b\n1,2,3\n4\n";
        assert_eq!(
            rows(ragged, Options::new()),
            Err(CsvError::RaggedRow {
                line: 2,
                expected: 2,
                found: 3
            })
        );
        let tolerant = rows(ragged, Options::new().tolerant()).expect("tolerant");
        assert_eq!(tolerant, [vec!["1", "2", "3"], vec!["4"]]);

        assert_eq!(
            rows("x\n\"open\nnever closed", NO_HEADER),
            Err(CsvError::UnterminatedQuote { line: 2 })
        );
        assert_eq!(
            rows("x\n\"open\nnever closed", NO_HEADER.tolerant()).expect("tolerant"),
            [vec!["x"], vec!["open\nnever closed"]]
        );
        assert_eq!(
            rows("\"a\"b,c\n", NO_HEADER),
            Err(CsvError::TextAfterQuote { line: 1, column: 1 })
        );
        assert_eq!(
            rows("\"a\"b,c\n", NO_HEADER.tolerant()).expect("tolerant"),
            [vec!["ab", "c"]]
        );
        assert_eq!(
            rows("a,b\"c\n", NO_HEADER),
            Err(CsvError::QuoteInUnquotedField { line: 1, column: 2 })
        );
        assert_eq!(
            rows("a,b\"c\n", NO_HEADER.tolerant()).expect("tolerant"),
            [vec!["a", "b\"c"]]
        );

        let invalid = b"ok,\xFF\xFEbad\n";
        assert!(matches!(
            Reader::new(invalid, NO_HEADER).and_then(|mut r| r.next_row().map(|_| ())),
            Err(CsvError::InvalidUtf8 { line: 1, column: 2 })
        ));
        let mut reader = Reader::new(invalid, NO_HEADER.tolerant()).expect("options");
        let row = reader.next_row().expect("tolerant").expect("one row");
        assert_eq!(row.get(1), Some("\u{FFFD}\u{FFFD}bad"));
        // Tolerant mode says what it read around, so a caller can refuse.
        assert_eq!(reader.repairs().invalid_utf8, Some((1, 2)));
        assert_eq!(
            reader.repairs().to_error(),
            Some(CsvError::InvalidUtf8 { line: 1, column: 2 })
        );
        let mut reader =
            Reader::new(b"x\n\"open\nnever closed", NO_HEADER.tolerant()).expect("options");
        while reader.next_row().expect("tolerant").is_some() {}
        assert_eq!(
            reader.repairs().to_error(),
            Some(CsvError::UnterminatedQuote { line: 2 })
        );
        // Loose but undamaged input repairs nothing.
        let mut reader =
            Reader::new(b"a,b\"c\n\"q\"x\n1\n", NO_HEADER.tolerant()).expect("options");
        while reader.next_row().expect("tolerant").is_some() {}
        assert_eq!(reader.repairs(), Repairs::default());
        // The bad byte's own line, inside a quoted field spanning lines.
        assert!(matches!(
            Reader::new(b"\"a\nb\n\xFF\"\n", NO_HEADER).and_then(|mut r| r.next_row().map(|_| ())),
            Err(CsvError::InvalidUtf8 { line: 3, column: 1 })
        ));

        assert!(matches!(
            Reader::new(b"a,b,a\n", Options::new()),
            Err(CsvError::DuplicateHeader {
                first: 1,
                second: 3,
                ..
            })
        ));
        assert!(matches!(
            Reader::new(b"", Options::new()),
            Err(CsvError::MissingHeader)
        ));
        assert!(matches!(
            Reader::new(b"a", Options::new().quote(Some(b','))),
            Err(CsvError::InvalidOptions { .. })
        ));
    }

    #[test]
    fn the_bounds_on_a_record_are_enforced() {
        let narrow = Options {
            max_fields: 2,
            ..NO_HEADER
        };
        assert_eq!(rows("a,b\n", narrow).expect("within the bound").len(), 1);
        assert_eq!(
            rows("a,b\nc,d,e\n", narrow),
            Err(CsvError::TooManyFields { line: 2, limit: 2 })
        );
        let short = Options {
            max_field_len: 4,
            ..NO_HEADER
        };
        assert_eq!(
            rows("abcd,\"abcde\"\n", short),
            Err(CsvError::FieldTooLong {
                line: 1,
                column: 2,
                limit: 4
            })
        );
        // Without quoting, a quote character is data like any other.
        let unquoted = rows("a\"b,\"c\n", NO_HEADER.quote(None)).expect("rows");
        assert_eq!(unquoted, [vec!["a\"b", "\"c"]]);
    }

    #[test]
    fn trimming_touches_only_whitespace_outside_quotes() {
        let text = " name , value \n  a ,\t\" b \"  \n";
        let options = Options::new().trim(Trim::All);
        let mut reader = Reader::new(text.as_bytes(), options).expect("header");
        assert_eq!(reader.headers(), ["name", "value"]);
        let row = reader.next_row().expect("row").expect("one row");
        assert_eq!((row.get(0), row.get(1)), (Some("a"), Some(" b ")));

        // Without trimming the spaces are data.
        let untrimmed = rows(" a , b\n", NO_HEADER).expect("rows");
        assert_eq!(untrimmed, [vec![" a ", " b"]]);

        let tsv = rows("a\tb c\t\n", Options::tsv().has_header(false)).expect("rows");
        assert_eq!(tsv, [vec!["a", "b c", ""]]);
        // A tab that is the delimiter is never trimmed away as padding:
        // empty fields between tabs stay fields.
        let trimmed_tsv = Options::tsv().has_header(false).trim(Trim::All);
        let sparse = rows(" a \t\t  \tb\n\t\t\t\n", trimmed_tsv).expect("rows");
        assert_eq!(sparse, [vec!["a", "", "", "b"], vec!["", "", "", ""]]);
    }

    #[test]
    fn typed_fields_report_the_row_the_column_and_its_header() {
        let text = "id,speed,alive,tag\n7,2.5,yes,x\n8,fast,,\n";
        let table = Table::parse(text.as_bytes(), Options::new()).expect("table");
        assert_eq!((table.row_count(), table.column_count()), (2, 4));
        assert_eq!(table.columns(["tag", "id"]), Ok([3, 0]));
        assert!(matches!(
            table.columns(["id", "nope"]),
            Err(CsvError::UnknownColumn { .. })
        ));
        assert_eq!(table.parse_at::<u32>(0, 0), Ok(7));
        assert_eq!(table.parse_at::<f32>(0, 1), Ok(2.5));
        assert_eq!(table.parse_at::<bool>(0, 2), Ok(true));
        assert_eq!(table.parse_at::<char>(0, 3), Ok('x'));
        assert_eq!(table.parse_at::<Option<bool>>(1, 2), Ok(None));
        assert_eq!(table.get_by_name(1, "speed"), Some("fast"));
        assert_eq!(table.row(0).collect::<Vec<_>>(), ["7", "2.5", "yes", "x"]);
        assert_eq!(
            table.parse_at::<f32>(1, 1),
            Err(CsvError::InvalidField {
                line: 3,
                column: 2,
                header: Some("speed".to_owned()),
                expected: "a finite number",
                text: "fast".to_owned(),
            })
        );
        assert_eq!(
            table.parse_at::<u8>(1, 9),
            Err(CsvError::MissingField {
                line: 3,
                column: 10
            })
        );
        assert!(
            table.parse_at::<u8>(0, 1).is_err(),
            "2.5 is not a whole number"
        );
        assert!(<f64 as FromField>::from_field("inf").is_none());
        assert_eq!(<i16 as FromField>::from_field(" -12 "), Some(-12));

        let mut reader = Reader::new(text.as_bytes(), Options::new()).expect("header");
        let _ = reader.next_row().expect("first");
        let second = reader.next_row().expect("second").expect("a row");
        assert_eq!(second.parse_or(2, true), Ok(true));
        assert_eq!(second.parse_or(7, 9_u8), Ok(9));
        assert!(second.parse_or(1, 0.0_f32).is_err());
    }

    #[test]
    fn what_the_writer_writes_the_reader_reads_back() {
        let records: [&[&str]; 5] = [
            &["plain", "with,comma", "with \"quote\""],
            &["line\nbreak", " padded ", ""],
            &[""],
            &["ünïcödé", "tab\there", "\r"],
            &["", "", ""],
        ];
        for terminator in [Terminator::Crlf, Terminator::Lf] {
            for quoting in [Quoting::Necessary, Quoting::Always] {
                let mut writer = Writer::new(WriteOptions {
                    terminator,
                    quoting,
                    bom: true,
                    ..WriteOptions::default()
                });
                for record in records {
                    writer.row(record);
                }
                let text = writer.finish();
                let back = rows(&text, NO_HEADER.tolerant()).expect("the writer's own output");
                let expected: Vec<Vec<String>> = records
                    .iter()
                    .map(|record| record.iter().map(|&field| field.to_owned()).collect())
                    .collect();
                assert_eq!(back, expected, "{terminator:?} {quoting:?}");
            }
        }

        let mut writer = Writer::default();
        writer.field("n").display(1.5).display(-3).end_row();
        assert_eq!(writer.as_str(), "n,1.5,-3\r\n");

        // A first field that looks like a comment to the intended reader
        // is quoted, so the record is read back and not skipped.
        let mut writer = Writer::new(WriteOptions {
            comment: Some("#"),
            ..WriteOptions::default()
        });
        writer.row(["#1", "#x"]).row(["plain", "#y"]);
        let text = writer.finish();
        assert_eq!(text, "\"#1\",#x\r\nplain,#y\r\n");
        let back = rows(&text, NO_HEADER.comment("#")).expect("rows");
        assert_eq!(back, [vec!["#1", "#x"], vec!["plain", "#y"]]);
    }

    #[test]
    fn a_wide_header_row_is_checked_for_duplicates_in_n_log_n() {
        // The default field limit, distinct names: no quadratic check.
        let names: Vec<String> = (0..65_536).map(|index| format!("c{index}")).collect();
        let mut header = names.join(",");
        header.push('\n');
        let reader = Reader::new(header.as_bytes(), Options::new()).expect("distinct names");
        assert_eq!(reader.headers().len(), 65_536);
        let mut duplicated = names[..65_535].join(",");
        duplicated.push_str(",c7\n");
        assert!(matches!(
            Reader::new(duplicated.as_bytes(), Options::new()),
            Err(CsvError::DuplicateHeader {
                first: 8,
                second: 65_536,
                ..
            })
        ));
    }

    #[test]
    fn an_over_long_field_is_refused_while_it_is_read() {
        let mut options = NO_HEADER.tolerant();
        options.max_field_len = 16;
        let mut text = String::from("\"");
        text.push_str(&"a".repeat(1 << 20));
        assert!(matches!(
            rows(&text, options),
            Err(CsvError::FieldTooLong { limit: 16, .. })
        ));
        assert!(matches!(
            rows(&"b".repeat(17), options),
            Err(CsvError::FieldTooLong { .. })
        ));
        assert_eq!(
            rows(&"b".repeat(16), options).expect("at the limit")[0][0].len(),
            16
        );
        // Hostile option values are refused or bounded, not trusted.
        let mut zero = NO_HEADER;
        zero.max_field_len = 0;
        assert_eq!(rows("", zero).expect("nothing to read").len(), 0);
        assert!(rows("x", zero).is_err());
    }

    #[test]
    fn an_empty_record_and_a_leading_byte_order_mark_survive_a_round_trip() {
        let mut writer = Writer::default();
        writer.row(["a"]).end_row().row(["b"]);
        writer.row(["\u{FEFF}c", "\u{FEFF}d"]);
        let text = writer.finish();
        let back = rows(&text, NO_HEADER.tolerant()).expect("rows");
        assert_eq!(
            back,
            [
                vec!["a"],
                vec![""],
                vec!["b"],
                vec!["\u{FEFF}c", "\u{FEFF}d"]
            ]
        );
        let mut first = Writer::default();
        first.row(["\u{FEFF}x", "y"]);
        let back = rows(&first.finish(), NO_HEADER).expect("rows");
        assert_eq!(back, [vec!["\u{FEFF}x", "y"]]);
    }
}

#[cfg(test)]
mod gap_tests {
    use super::*;

    #[test]
    fn error_messages_name_where_and_what() {
        let cases = [
            (
                CsvError::InvalidOptions { reason: "bad" },
                "invalid options: bad",
            ),
            (
                CsvError::UnterminatedQuote { line: 3 },
                "line 3: a quoted field is never closed",
            ),
            (
                CsvError::TextAfterQuote { line: 2, column: 4 },
                "line 2, column 4: text follows the closing quote",
            ),
            (
                CsvError::QuoteInUnquotedField { line: 2, column: 1 },
                "line 2, column 1: a quote inside an unquoted field",
            ),
            (
                CsvError::RaggedRow {
                    line: 5,
                    expected: 3,
                    found: 2,
                },
                "line 5: the record has 2 fields where 3 are required",
            ),
            (
                CsvError::InvalidUtf8 { line: 1, column: 2 },
                "line 1, column 2: the field is not UTF-8",
            ),
            (
                CsvError::DuplicateHeader {
                    name: "a".into(),
                    first: 1,
                    second: 3,
                },
                "the header names \"a\" twice, in columns 1 and 3",
            ),
            (
                CsvError::MissingHeader,
                "a header row is required and the input is empty",
            ),
            (
                CsvError::UnknownColumn { name: "x".into() },
                "the header has no column named \"x\"",
            ),
            (
                CsvError::MissingField { line: 4, column: 9 },
                "line 4: the record has no column 9",
            ),
            (
                CsvError::InvalidField {
                    line: 2,
                    column: 1,
                    header: Some("id".into()),
                    expected: "a number",
                    text: "zz".into(),
                },
                "line 2, column 1 (id): \"zz\" is not a number",
            ),
            (
                CsvError::InvalidField {
                    line: 2,
                    column: 1,
                    header: None,
                    expected: "a number",
                    text: "zz".into(),
                },
                "line 2, column 1: \"zz\" is not a number",
            ),
            (
                CsvError::TooManyFields { line: 1, limit: 2 },
                "line 1: the record has more than 2 fields",
            ),
            (
                CsvError::FieldTooLong {
                    line: 1,
                    column: 2,
                    limit: 3,
                },
                "line 1, column 2: the field is longer than 3 bytes",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn bool_words_and_string_and_option_fields() {
        for word in ["false", "0", "No", " OFF "] {
            assert_eq!(bool::from_field(word), Some(false), "{word}");
        }
        for word in ["true", "1", "yes", "On"] {
            assert_eq!(bool::from_field(word), Some(true), "{word}");
        }
        assert_eq!(bool::from_field("maybe"), None);
        assert_eq!(String::from_field(" a b "), Some(" a b ".to_owned()));
        assert_eq!(<Option<u8>>::from_field("  "), Some(None));
        assert_eq!(<Option<u8>>::from_field("7"), Some(Some(7)));
        assert_eq!(<Option<u8>>::from_field("x"), None);
    }

    #[test]
    fn contradictory_options_are_refused() {
        let refusal = |options: Options| Reader::new(b"a\n", options).err();
        let invalid = |reason| Some(CsvError::InvalidOptions { reason });
        let delimiter = "the delimiter must be an ASCII character other than a line end";
        assert_eq!(refusal(Options::new().delimiter(b'\n')), invalid(delimiter));
        assert_eq!(refusal(Options::new().delimiter(0xC3)), invalid(delimiter));
        assert_eq!(
            refusal(Options::new().quote(Some(b'\r'))),
            invalid("the quote must be an ASCII character other than a line end")
        );
        assert_eq!(
            refusal(Options::new().quote(Some(b','))),
            invalid("the quote and the delimiter are the same character")
        );
        assert_eq!(
            refusal(Options::new().comment("")),
            invalid("the comment prefix is empty")
        );
        assert_eq!(Options::default(), Options::new());
    }

    #[test]
    fn repairs_report_the_first_damage_as_an_error() {
        assert_eq!(Repairs::default().to_error(), None);
        let both = Repairs {
            unterminated_quote: Some(2),
            invalid_utf8: Some((1, 1)),
        };
        assert_eq!(
            both.to_error(),
            Some(CsvError::UnterminatedQuote { line: 2 })
        );
        let utf8 = Repairs {
            unterminated_quote: None,
            invalid_utf8: Some((4, 2)),
        };
        assert_eq!(
            utf8.to_error(),
            Some(CsvError::InvalidUtf8 { line: 4, column: 2 })
        );
    }

    #[test]
    fn reader_column_lookup_and_row_accessors() {
        let mut reader = Reader::new(b"id,name\n1,a\n2,b\n", Options::new()).expect("reader");
        assert_eq!(reader.columns(["name", "id"]), Ok([1, 0]));
        assert_eq!(
            reader.columns(["id", "zip"]),
            Err(CsvError::UnknownColumn { name: "zip".into() })
        );
        assert_eq!(reader.line(), 2);
        let row = reader.next_row().expect("row").expect("some");
        assert!(!row.is_empty());
        assert_eq!(row.len(), 2);
        assert_eq!(row.parse::<u32>(0), Ok(1));
        assert_eq!(
            row.parse::<u32>(1),
            Err(CsvError::InvalidField {
                line: 2,
                column: 2,
                header: Some("name".into()),
                expected: <u32 as FromField>::EXPECTED,
                text: "a".into(),
            })
        );
        assert_eq!(
            row.parse::<u32>(5),
            Err(CsvError::MissingField { line: 2, column: 6 })
        );
    }

    #[test]
    fn long_invalid_field_is_shortened_on_a_char_boundary() {
        let long = format!("a{}", "é".repeat(60));
        let csv = format!("v\n{long}\n");
        let mut reader = Reader::new(csv.as_bytes(), Options::new()).expect("reader");
        let row = reader.next_row().expect("row").expect("some");
        assert_eq!(
            row.parse::<u8>(0),
            Err(CsvError::InvalidField {
                line: 2,
                column: 1,
                header: Some("v".into()),
                expected: <u8 as FromField>::EXPECTED,
                text: format!("a{}…", "é".repeat(31)),
            })
        );
    }

    #[test]
    fn field_longer_than_limit_is_refused() {
        let mut options = Options::new().has_header(false);
        options.max_field_len = 3;
        let mut reader = Reader::new(b"abc,abcd\n", options).expect("reader");
        assert_eq!(
            reader.next_row().err(),
            Some(CsvError::FieldTooLong {
                line: 1,
                column: 2,
                limit: 3
            })
        );
    }

    #[test]
    fn doubled_quote_counts_toward_the_field_limit() {
        let mut options = Options::new().has_header(false);
        options.max_field_len = 2;
        let mut reader = Reader::new(
            b"\"ab\"\"\"
",
            options,
        )
        .expect("reader");
        assert_eq!(
            reader.next_row().err(),
            Some(CsvError::FieldTooLong {
                line: 1,
                column: 1,
                limit: 2
            })
        );
    }

    #[test]
    fn table_exposes_its_headers() {
        let table = Table::parse(b"a,b\n1,2\n", Options::new()).expect("table");
        assert_eq!(table.headers(), ["a", "b"]);
    }

    #[test]
    fn writer_replaces_unusable_delimiter_and_quote() {
        let options = WriteOptions {
            delimiter: 0xC3,
            quote: 0xE9,
            ..WriteOptions::default()
        };
        let mut writer = Writer::new(options);
        writer.row(["a,b", "c"]);
        assert_eq!(writer.finish(), "\"a,b\",c\r\n");
        let same = WriteOptions {
            delimiter: b';',
            quote: b';',
            ..WriteOptions::default()
        };
        let mut writer = Writer::new(same);
        writer.row(["x;y", "z"]);
        assert_eq!(writer.finish(), "\"x;y\";z\r\n");
    }

    #[test]
    fn finish_ends_a_record_in_progress() {
        let mut writer = Writer::default();
        writer.field("a").field("b");
        assert_eq!(writer.finish(), "a,b\r\n");
    }

    #[test]
    fn replacement_characters_count_toward_the_field_limit() {
        let mut options = Options::new().has_header(false).tolerant();
        options.max_field_len = 2;
        let mut reader = Reader::new(b"\xFF\n", options).expect("reader");
        assert_eq!(
            reader.next_row().err(),
            Some(CsvError::FieldTooLong {
                line: 1,
                column: 1,
                limit: 2
            })
        );
    }
}
