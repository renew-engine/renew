//! The lane witness binary: its one-line report and its refusal of
//! arguments.

#![allow(
    clippy::expect_used,
    reason = "a harness that cannot start the binary has nothing to report"
)]

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ui_digest"))
        .args(args)
        .output()
        .expect("the witness binary starts")
}

#[test]
fn it_prints_one_schema_versioned_line_and_is_repeatable() {
    let first = run(&[]);
    assert!(first.status.success());
    let text = String::from_utf8(first.stdout.clone()).expect("utf8");
    assert_eq!(text.lines().count(), 1);
    assert!(text.starts_with("{\"schema_version\":1,\"sample\":\"ui\",\"script\":\"menu\""));
    assert!(text.contains("\"digest\":\"0x"));
    assert_eq!(first.stdout, run(&[]).stdout, "same scenario, same digest");
}

#[test]
fn an_argument_is_refused_with_exit_two() {
    let out = run(&["extra"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, b"");
    assert!(String::from_utf8_lossy(&out.stderr).contains("takes no arguments"));
}
