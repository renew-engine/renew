//! How the command line of the project and asset subcommands is read:
//! what it accepts, and the message for each way it can be wrong.

// A test file: helpers outside `#[test]` functions set scenes up with
// `expect`, and a fixture is arithmetic between small counts.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use renew_cli::cli::{self, Command, ParseError, Parsed};

fn parse(words: &[&str]) -> Result<Parsed, ParseError> {
    let words: Vec<String> = words.iter().map(ToString::to_string).collect();
    cli::parse(&words)
}

#[test]
fn a_required_flag_that_is_missing_is_named_with_its_placeholder() {
    for (words, command, option) in [
        (
            vec!["texture", "--out", "a.png"],
            "texture",
            "--from <path>",
        ),
        (vec!["atlas", "--from", "dir"], "atlas", "--out <path>"),
        (vec!["shot"], "shot", "--out <path>"),
        (vec!["new"], "new", "<name>"),
        (vec!["audio-info"], "audio-info", "--from <path>"),
    ] {
        assert_eq!(
            parse(&words),
            Err(ParseError::MissingOption { command, option }),
            "{words:?}"
        );
    }
}

#[test]
fn json_and_help_are_accepted_anywhere_after_the_subcommand() {
    let Ok(Parsed::Run(invocation)) = parse(&["compile", "--json", "--check"]) else {
        panic!("compile --json --check did not parse");
    };
    assert_eq!(invocation.command, Command::Compile);
    assert!(invocation.json);
    assert!(invocation.options.switch("--check"));
    for word in ["help", "--help", "-h"] {
        assert_eq!(
            parse(&["compile", word]),
            Ok(Parsed::Help { json: false }),
            "{word}"
        );
    }
    assert_eq!(
        parse(&["--json", "compile", "help"]),
        Ok(Parsed::Help { json: true })
    );
}

#[test]
fn flags_that_belong_to_other_subcommands_are_refused_before_the_name() {
    for (words, stray) in [
        (vec!["--smoke", "compile"], "--smoke"),
        (vec!["--report", "r.json", "compile"], "--report"),
        (vec!["--output", "t.trace", "compile"], "--output"),
        (vec!["--input", "t.trace", "compile"], "--input"),
        (vec!["--verify", "compile"], "--verify"),
        (vec!["--from", "x", "compile"], "--from"),
    ] {
        assert_eq!(
            parse(&words),
            Err(ParseError::UnexpectedArgument(stray.to_string())),
            "{words:?}"
        );
    }
}

#[test]
fn repeated_stray_and_valueless_flags_are_refused() {
    assert_eq!(
        parse(&["new", "a", "--template", "x", "--template", "y"]),
        Err(ParseError::UnexpectedArgument(
            "--template given twice".to_string()
        ))
    );
    assert_eq!(
        parse(&["compile", "--timeout"]),
        Err(ParseError::MissingValue("--timeout"))
    );
    assert_eq!(
        parse(&["compile", "--bogus"]),
        Err(ParseError::UnexpectedArgument("--bogus".to_string()))
    );
    assert_eq!(
        parse(&["doc", "a", "b"]),
        Err(ParseError::UnexpectedArgument("b".to_string()))
    );
    assert_eq!(
        parse(&["compile", "extra"]),
        Err(ParseError::UnexpectedArgument("extra".to_string()))
    );
}

#[test]
fn a_repeatable_flag_collects_every_value() {
    let Ok(Parsed::Run(invocation)) = parse(&[
        "headless",
        "--features",
        "a",
        "--features",
        "b",
        "--ticks",
        "5",
    ]) else {
        panic!("did not parse");
    };
    assert_eq!(
        invocation
            .options
            .values_of("--features")
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(invocation.options.value("--ticks"), Some("5"));
    assert_eq!(invocation.options.value("--seed"), None);
}
