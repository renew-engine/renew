//! The `renew-mcp` binary's command line: what it accepts, what it refuses
//! and how it exits.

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

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("binary-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// Run the server with `arguments`, feeding it `input` on standard input.
fn run(arguments: &[&str], directory: Option<&Path>, input: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_renew-mcp"));
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let mut child = command.spawn().expect("the server starts");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        // A server that refuses its arguments exits before reading; the
        // write may then find the pipe closed, which is fine.
        let _ = stdin.write_all(input.as_bytes());
    }
    child.wait_with_output().expect("the server ends")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn help_and_version_print_and_exit_cleanly() {
    for flag in ["--help", "-h"] {
        let output = run(&[flag], None, "");
        assert_eq!(output.status.code(), Some(0), "{flag}");
        let text = stdout(&output);
        assert!(text.starts_with("usage: renew-mcp"), "{text}");
        for option in ["--root", "--engine", "--timeout-secs", "--allow-network"] {
            assert!(text.contains(option), "{option} is not described: {text}");
        }
    }
    let output = run(&["--version"], None, "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output),
        format!("renew-mcp {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn bad_arguments_exit_with_the_usage_status() {
    let dir = scratch("refusals");
    fs::write(dir.join("a-file"), "x").expect("file");
    for (arguments, expected) in [
        (vec!["--frobnicate"], "unknown argument `--frobnicate`"),
        (
            vec!["--timeout-secs"],
            "--timeout-secs needs a whole number",
        ),
        (
            vec!["--timeout-secs", "0"],
            "--timeout-secs needs a whole number",
        ),
        (
            vec!["--timeout-secs", "soon"],
            "--timeout-secs needs a whole number",
        ),
    ] {
        let output = run(&arguments, Some(&dir), "");
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        let text = stderr(&output);
        assert!(text.contains(expected), "{arguments:?}: {text}");
        assert!(
            text.contains("usage: renew-mcp"),
            "usage follows the complaint: {text}"
        );
        assert!(stdout(&output).is_empty(), "nothing but protocol on stdout");
    }
    let file = dir.join("a-file").display().to_string();
    let output = run(&["--root", &file], None, "");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("not a directory"),
        "{}",
        stderr(&output)
    );
    let missing = dir.join("nowhere").display().to_string();
    let output = run(&["--root", &missing], None, "");
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("not a directory"));

    let not_engine = dir.display().to_string();
    let output = run(&["--engine", &not_engine], Some(&dir), "");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("not a renew engine checkout"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_server_serves_the_directory_it_is_given_until_its_input_ends() {
    let root = scratch("serve");
    let engine = scratch("serve-engine");
    fs::write(
        engine.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("engine manifest");
    let ping = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#,
        "\n"
    );
    let engine_text = engine.display().to_string();
    let root_text = root.display().to_string();
    let output = run(
        &[
            "--root",
            &root_text,
            "--engine",
            &engine_text,
            "--timeout-secs",
            "30",
            "--allow-network",
        ],
        None,
        ping,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let banner = stderr(&output);
    assert!(
        banner.contains("serving") && banner.contains("2026-07-28"),
        "{banner}"
    );
    let lines: Vec<String> = stdout(&output).lines().map(ToString::to_string).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains(r#""id":1"#) && lines[0].contains("supportedVersions"),
        "{}",
        lines[0]
    );

    // With no --root the working directory is served.
    let output = run(&[], Some(&root), ping);
    assert_eq!(output.status.code(), Some(0));
    let name = root
        .file_name()
        .expect("leaf")
        .to_string_lossy()
        .into_owned();
    assert!(stderr(&output).contains(&name), "{}", stderr(&output));
    assert!(stdout(&output).contains("supportedVersions"));
}

#[cfg(unix)]
#[test]
fn an_unreadable_input_ends_the_server_with_a_failure() {
    // Standard input is a directory: reading it fails, and the server says
    // so and exits non-zero rather than looking like a clean end.
    let root = scratch("unreadable-input");
    let output = Command::new(env!("CARGO_BIN_EXE_renew-mcp"))
        .arg("--root")
        .arg(&root)
        .stdin(fs::File::open(&root).expect("a directory handle"))
        .output()
        .expect("runs");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("reading standard input failed"),
        "{}",
        stderr(&output)
    );
}

#[cfg(unix)]
#[test]
fn a_working_directory_that_is_gone_is_a_usage_error() {
    let root = scratch("gone-cwd");
    let doomed = root.join("doomed");
    fs::create_dir_all(&doomed).expect("dir");
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "cd '{}' && rmdir '{}' && exec '{}'",
            doomed.display(),
            doomed.display(),
            env!("CARGO_BIN_EXE_renew-mcp")
        ))
        .stdin(Stdio::null())
        .output()
        .expect("runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("cannot read the working directory"),
        "{}",
        stderr(&output)
    );
}
