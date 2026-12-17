//! The project subcommands (`new`, `compile`, `project-test`, `headless`,
//! `shot`) driven as library calls against throwaway cargo projects.
//!
//! The projects are dependency-free packages whose binary speaks the run
//! protocol a framework game does (`--headless`, `--shot`, `--ticks`,
//! `--seed`, `--json`), so a build takes a second and needs no network.
//! A `mode.txt` beside the manifest steers how the fake game misbehaves.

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
use std::path::{Path, PathBuf};
use std::time::Duration;

use renew_cli::cli::{self, Parsed};
use renew_cli::json::Value;
use renew_cli::tasks::{self, Context, Limits, Observer, Outcome, Quiet, TaskError};

const GAME: &str = r#"
use std::fs;

const PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0xd, 0xa, 0x1a, 0xa, 0x0, 0x0, 0x0, 0xd, 0x49, 0x48, 0x44, 0x52, 0x0,
    0x0, 0x0, 0x1, 0x0, 0x0, 0x0, 0x1, 0x8, 0x6, 0x0, 0x0, 0x0, 0x1f, 0x15, 0xc4, 0x89, 0x0, 0x0,
    0x0, 0xd, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x0, 0x5,
    0x0, 0x1, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x0, 0x0, 0x0, 0x0, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn unused_helper() {
    let unused = 1;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let mode = fs::read_to_string("mode.txt").unwrap_or_default();
    let mode = mode.trim().to_string();
    let ticks: u64 = value("--ticks").and_then(|t| t.parse().ok()).unwrap_or(1);
    let seed: u64 = value("--seed").and_then(|t| t.parse().ok()).unwrap_or(7);
    println!("game chatter");
    if mode == "sleep" {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    if mode == "noisy" {
        println!("{}", "\u{e9}".repeat(20000));
        std::process::exit(3);
    }
    if mode == "fail" {
        eprintln!("boom");
        std::process::exit(3);
    }
    if mode == "silent" {
        return;
    }
    let mut digest = ticks * 1000 + seed;
    if mode == "differ" {
        let n: u64 = fs::read_to_string("count.txt")
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        fs::write("count.txt", (n + 1).to_string()).unwrap();
        digest += n;
    }
    if let Some(path) = value("--shot") {
        match mode.as_str() {
            "noshot" => {}
            "badpng" => fs::write(&path, b"not a png").unwrap(),
            _ => fs::write(&path, PNG).unwrap(),
        }
    }
    let kind = if value("--shot").is_some() { "shot" } else { "headless" };
    println!(
        "{{\"mode\":\"{kind}\",\"ticks\":{ticks},\"seed\":{seed},\"digest\":\"{digest:016x}\",\"wall_nanos\":5000000,\"shots\":[]}}"
    );
    // Lines after the report that are not reports: not JSON at all, and
    // JSON with no digest.
    println!("{{broken");
    println!("{{\"unrelated\":1}}");
}
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("project-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// The package name for `name` in `dir`: unique per directory, because
/// cargo derives a package's artifact names from its name, version and
/// workspace-relative path, and the build directory is shared.
fn unique(dir: &Path, name: &str) -> String {
    let leaf = dir
        .file_name()
        .map_or_else(String::new, |leaf| leaf.to_string_lossy().into_owned());
    format!("{name}-{leaf}")
}

fn manifest(dir: &Path, name: &str, extra: &str) -> String {
    let name = unique(dir, name);
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n{extra}"
    )
}

/// A buildable package whose binary is the fake game.
fn game(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("Cargo.toml"),
        manifest(dir, name, "[features]\nextra = []\n"),
    )
    .expect("manifest");
    fs::write(dir.join("src/main.rs"), GAME).expect("source");
}

fn parse(words: &[&str]) -> cli::Invocation {
    let words: Vec<String> = words.iter().map(ToString::to_string).collect();
    match cli::parse(&words) {
        Ok(Parsed::Run(invocation)) => invocation,
        other => panic!("{words:?} did not parse to a run: {other:?}"),
    }
}

fn context(cwd: &Path, offline: bool) -> Context {
    Context {
        cwd: cwd.to_path_buf(),
        limits: Limits {
            timeout: Duration::from_secs(300),
            output_bytes: 1 << 20,
            offline,
        },
        engine: None,
    }
}

fn go(words: &[&str], cwd: &Path) -> Result<Outcome, TaskError> {
    tasks::run(&parse(words), &context(cwd, true), &mut Quiet)
}

fn text<'a>(outcome: &'a Outcome, name: &str) -> &'a str {
    outcome
        .field(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no string field `{name}` in {:?}", outcome.fields))
}

fn number(outcome: &Outcome, name: &str) -> i64 {
    match outcome.field(name) {
        Some(Value::Number(n)) => *n,
        other => panic!("no number field `{name}`: {other:?}"),
    }
}

fn flag(outcome: &Outcome, name: &str) -> bool {
    outcome
        .field(name)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("no bool field `{name}`"))
}

#[test]
fn a_new_project_is_written_from_its_template() {
    let dir = scratch("new");
    let outcome = go(
        &[
            "new",
            "my-game",
            "--template",
            "headless",
            "--engine",
            "git",
            "--rev",
            "91ba705",
        ],
        &dir,
    )
    .expect("created");
    assert!(outcome.ok);
    let project = dir.join("my-game");
    for file in [
        "Cargo.toml",
        "src/main.rs",
        "README.md",
        "AGENTS.md",
        "CLAUDE.md",
        ".mcp.json",
        ".gitignore",
    ] {
        assert!(project.join(file).is_file(), "{file} was not written");
    }
    let manifest = fs::read_to_string(project.join("Cargo.toml")).expect("manifest");
    assert!(manifest.contains("rev = \"91ba705\""), "{manifest}");
    assert!(!manifest.contains("{{"), "{manifest}");
    assert_eq!(text(&outcome, "template"), "headless");
    let engine = outcome.field("engine").expect("engine field");
    assert_eq!(engine.get("kind").and_then(Value::as_str), Some("git"));
    assert_eq!(engine.get("rev").and_then(Value::as_str), Some("91ba705"));

    // An empty existing directory is fine; a non-empty one is refused and
    // nothing in it is touched.
    fs::create_dir_all(dir.join("empty-one")).expect("dir");
    go(&["new", "empty-one", "--engine", "git"], &dir).expect("an empty directory is reused");
    let refused = go(&["new", "my-game", "--engine", "git"], &dir).expect_err("not empty");
    assert!(refused.0.contains("exists and is not empty"), "{refused}");
}

#[test]
fn a_new_project_names_the_engine_by_path_or_by_tag() {
    let dir = scratch("new-engine");
    // The default with no checkout in reach is the git tag of this tool.
    let outcome = go(&["new", "tagged", "--engine", "git"], &dir).expect("created");
    let engine = outcome.field("engine").expect("engine");
    assert_eq!(
        engine.get("rev").and_then(Value::as_str),
        Some(concat!("v", env!("CARGO_PKG_VERSION")))
    );

    // A path engine points at the checkout the tool was built from.
    let outcome = go(
        &["new", "pathed", "--template", "2d", "--engine", "path"],
        &dir,
    )
    .expect("created");
    let engine = outcome.field("engine").expect("engine");
    assert_eq!(engine.get("kind").and_then(Value::as_str), Some("path"));
    let manifest = fs::read_to_string(dir.join("pathed/Cargo.toml")).expect("manifest");
    assert!(manifest.contains("path = \""), "{manifest}");
    let mcp = fs::read_to_string(dir.join("pathed/.mcp.json")).expect("mcp");
    assert!(mcp.contains("--engine"), "{mcp}");
}

#[test]
fn a_new_project_refuses_what_it_cannot_make() {
    let dir = scratch("new-refusals");
    for (words, expected) in [
        (vec!["new", "2fast"], "not a usable project name"),
        (vec!["new", "con"], "not a usable project name"),
        (
            vec!["new", "okay", "--template", "nope"],
            "no template `nope`",
        ),
        (
            vec!["new", "okay", "--engine", "svn"],
            "the choices are path and git",
        ),
        (
            vec!["new", "okay", "--engine", "path", "--rev", "v1"],
            "--rev goes with --engine git",
        ),
    ] {
        let error = go(&words, &dir).expect_err("refused");
        assert!(error.0.contains(expected), "{words:?}: {error}");
    }
    assert!(!dir.join("okay").exists(), "a refused project wrote files");

    // With no engine anywhere above, an explicit `--engine path` has
    // nothing to point at; a context carrying a bogus engine finds none.
    let mut lonely = context(&dir, true);
    lonely.engine = Some(dir.join("not-an-engine"));
    let error = tasks::run(
        &parse(&["new", "okay", "--engine", "path"]),
        &lonely,
        &mut Quiet,
    )
    .expect_err("no checkout");
    assert!(error.0.contains("no engine checkout was found"), "{error}");
    // Without the flag the same context falls back to the git tag.
    let outcome = tasks::run(&parse(&["new", "okay"]), &lonely, &mut Quiet).expect("falls back");
    let engine = outcome.field("engine").expect("engine");
    assert_eq!(engine.get("kind").and_then(Value::as_str), Some("git"));
}

fn compile_reports_diagnostics_and_executables(dir: &Path) {
    reset(dir);

    let checked = go(&["compile", "--check"], dir).expect("check runs");
    assert!(checked.ok, "{}", checked.text);
    assert_eq!(text(&checked, "verb"), "check");
    assert_eq!(number(&checked, "errors"), 0);
    assert!(number(&checked, "warnings") >= 1, "{}", checked.text);
    assert!(checked.text.contains("check succeeded"), "{}", checked.text);
    let diagnostics = checked
        .field("diagnostics")
        .and_then(Value::as_array)
        .expect("diagnostics");
    assert!(
        diagnostics.iter().any(|d| d
            .get("file")
            .and_then(Value::as_str)
            .map(|f| f.replace(std::path::MAIN_SEPARATOR, "/"))
            == Some("src/main.rs".to_string())),
        "{}",
        checked.text
    );

    let built = go(&["compile", "--project", ".", "--release"], dir).expect("build runs");
    assert!(built.ok, "{}", built.text);
    assert_eq!(text(&built, "verb"), "build");
    let executables = built
        .field("executables")
        .and_then(Value::as_array)
        .expect("executables");
    assert_eq!(
        executables.len(),
        1,
        "the test harness is not the program: {executables:?}"
    );
    assert_eq!(
        executables[0]
            .get("name")
            .and_then(Value::as_str)
            .map(|name| name.starts_with("fakegame-")),
        Some(true)
    );
}

fn compile_finds_the_project_above_the_working_directory(dir: &Path) {
    reset(dir);
    fs::create_dir_all(dir.join("src/deeper")).expect("deeper");
    let outcome = go(&["compile", "--check"], &dir.join("src/deeper")).expect("found above");
    assert!(outcome.ok, "{}", outcome.text);
    assert!(
        text(&outcome, "project").ends_with(&*dir.file_name().expect("a leaf").to_string_lossy()),
        "{}",
        text(&outcome, "project")
    );
}

#[test]
fn compile_errors_are_reduced_to_file_and_line() {
    let dir = scratch("compile-error");
    game(&dir, "broken");
    fs::write(
        dir.join("src/main.rs"),
        "fn main() {\n    let x: u32 = \"text\";\n}\n",
    )
    .expect("source");
    let outcome = go(&["compile", "--check"], &dir).expect("check runs");
    assert!(!outcome.ok);
    assert!(!flag(&outcome, "succeeded"));
    assert!(number(&outcome, "errors") >= 1);
    assert!(outcome.text.contains("check failed"), "{}", outcome.text);
    let first = &outcome
        .field("diagnostics")
        .and_then(Value::as_array)
        .expect("diagnostics")[0];
    assert_eq!(first.get("level").and_then(Value::as_str), Some("error"));
    assert_eq!(
        first
            .get("file")
            .and_then(Value::as_str)
            .map(|file| file.replace(std::path::MAIN_SEPARATOR, "/")),
        Some("src/main.rs".to_string())
    );
    assert_eq!(first.get("line"), Some(&Value::Number(2)));
    assert!(
        outcome.text.contains("mismatched types"),
        "{}",
        outcome.text
    );
    assert!(
        outcome.field("stderr_tail").is_none(),
        "had compiler errors"
    );
}

#[test]
fn a_build_that_fails_without_a_compiler_message_shows_cargos_own_words() {
    let dir = scratch("compile-manifest");
    game(&dir, "fakegame");
    // An unresolvable dependency fails cargo before any compiler runs, and
    // offline it says so.
    fs::write(
        dir.join("Cargo.toml"),
        manifest(
            &dir,
            "fakegame",
            "[dependencies]\nrenew-no-such-crate-anywhere = \"1\"\n",
        ),
    )
    .expect("manifest");
    let outcome = go(&["compile", "--check"], &dir).expect("cargo runs");
    assert!(!outcome.ok);
    assert_eq!(number(&outcome, "errors"), 0);
    assert!(
        text(&outcome, "stderr_tail").contains("renew-no-such-crate-anywhere"),
        "{}",
        outcome.text
    );
    assert!(
        outcome.text.contains("run `cargo fetch`"),
        "the offline hint is missing: {}",
        outcome.text
    );

    // Online the same failure carries no offline hint.
    let online = tasks::run(
        &parse(&["compile", "--check"]),
        &context(&dir, false),
        &mut Quiet,
    );
    if let Ok(online) = online {
        assert!(
            !online.text.contains("run `cargo fetch`"),
            "{}",
            online.text
        );
    }
}

fn the_timeout_flag_is_checked(dir: &Path) {
    reset(dir);
    for (value, expected) in [
        ("0", "at least 1 second"),
        ("soon", "not a number this flag accepts"),
    ] {
        let error = go(&["compile", "--timeout", value], dir).expect_err("refused");
        assert!(error.0.contains(expected), "{value}: {error}");
    }
    let outcome = go(&["compile", "--check", "--timeout", "600"], dir).expect("accepted");
    assert!(outcome.ok, "{}", outcome.text);
}

#[test]
fn a_project_directory_needs_a_manifest() {
    let dir = scratch("no-manifest");
    let error = go(&["compile", "--project", "nowhere"], &dir).expect_err("no manifest");
    assert!(error.0.contains("has no Cargo.toml"), "{error}");
    let error = go(&["compile"], &dir).expect_err("nothing above");
    assert!(
        error.0.contains("no Cargo.toml declaring a package"),
        "{error}"
    );
}

#[test]
fn project_test_counts_passes_failures_and_ignores() {
    let dir = scratch("project-test");
    game(&dir, "fakegame");
    fs::write(
        dir.join("src/main.rs"),
        "fn main() {}\n\
         #[cfg(test)]\nmod tests {\n\
         #[test] fn adds() { assert_eq!(1 + 1, 2); }\n\
         #[test] fn also_adds() { assert_eq!(2 + 2, 4); }\n\
         #[test] fn subtracts_wrongly() { assert_eq!(3 - 1, 3); }\n\
         #[test] fn prints_noise() { println!(\"{{oops\"); panic!(\"noisy\"); }\n\
         #[test] #[ignore] fn slow() {}\n}\n",
    )
    .expect("source");
    let outcome = go(&["project-test"], &dir).expect("tests run");
    assert!(!outcome.ok);
    assert_eq!(number(&outcome, "passed"), 2);
    assert_eq!(number(&outcome, "failed"), 2);
    assert_eq!(number(&outcome, "ignored"), 1);
    let failures = outcome
        .field("failures")
        .and_then(Value::as_array)
        .expect("failures");
    let names: Vec<&str> = failures.iter().filter_map(Value::as_str).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names.iter().any(|name| name.ends_with("subtracts_wrongly"))
            && names.iter().any(|name| name.ends_with("prints_noise")),
        "{names:?}"
    );
    assert!(outcome.text.contains("FAILED"), "{}", outcome.text);
    assert!(outcome.text.contains("tests failed"), "{}", outcome.text);
    assert!(text(&outcome, "output_tail").contains("subtracts_wrongly"));

    let filtered = go(&["project-test", "--filter", "also"], &dir).expect("filtered");
    assert!(filtered.ok, "{}", filtered.text);
    assert_eq!(number(&filtered, "passed"), 1);
    assert_eq!(number(&filtered, "failed"), 0);
    assert!(filtered.field("output_tail").is_none());
    assert!(filtered.text.contains("tests passed"), "{}", filtered.text);
}

fn headless_runs_report_the_digest(dir: &Path) {
    reset(dir);
    let outcome = go(
        &[
            "headless",
            "--ticks",
            "40",
            "--seed",
            "5",
            "--features",
            "extra",
        ],
        dir,
    )
    .expect("runs");
    assert!(outcome.ok, "{}", outcome.text);
    assert_eq!(text(&outcome, "digest"), "0000000000009c45");
    assert_eq!(number(&outcome, "ticks"), 40);
    assert_eq!(number(&outcome, "seed"), 5);
    assert_eq!(number(&outcome, "wall_ms"), 5);
    assert_eq!(text(&outcome, "mode"), "headless");
    assert_eq!(number(&outcome, "runs"), 1);
    assert!(flag(&outcome, "deterministic"));
    assert_eq!(text(&outcome, "output_tail"), "game chatter");
    assert!(
        outcome
            .text
            .contains("40 ticks headless, digest 000000000000"),
        "{}",
        outcome.text
    );

    let repeated = go(&["headless", "--repeat", "3"], dir).expect("repeats");
    assert!(repeated.ok);
    assert_eq!(number(&repeated, "runs"), 3);
    let digests = repeated
        .field("digests")
        .and_then(Value::as_array)
        .expect("digests");
    assert_eq!(digests.len(), 3);
    assert!(repeated.text.contains("all agree"), "{}", repeated.text);
}

fn differing_digests_fail_the_comparison(dir: &Path) {
    reset(dir);
    fs::write(dir.join("mode.txt"), "differ").expect("mode");
    let outcome = go(&["headless", "--repeat", "2"], dir).expect("runs");
    assert!(!outcome.ok);
    assert!(!flag(&outcome, "deterministic"));
    assert!(outcome.text.contains("DIFFER"), "{}", outcome.text);
    let digests = outcome
        .field("digests")
        .and_then(Value::as_array)
        .expect("digests");
    assert_ne!(digests[0], digests[1]);
}

fn a_game_that_fails_or_stays_silent_is_a_failed_run(dir: &Path) {
    reset(dir);
    fs::write(dir.join("mode.txt"), "fail").expect("mode");
    let failed = go(&["headless"], dir).expect("runs");
    assert!(!failed.ok);
    assert_eq!(text(&failed, "stage"), "headless");
    assert_eq!(text(&failed, "ending"), "exited with code 3");
    assert!(text(&failed, "output_tail").contains("boom"));
    assert!(
        failed.text.contains("exited with code 3"),
        "{}",
        failed.text
    );

    fs::write(dir.join("mode.txt"), "silent").expect("mode");
    let silent = go(&["headless"], dir).expect("runs");
    assert!(!silent.ok, "a run with no report is not a pass");
    assert_eq!(text(&silent, "stage"), "headless");
}

fn headless_flags_are_checked(dir: &Path) {
    reset(dir);
    for (words, expected) in [
        (vec!["headless", "--repeat", "0"], "--repeat takes 1 to 16"),
        (vec!["headless", "--repeat", "17"], "--repeat takes 1 to 16"),
        (
            vec!["headless", "--ticks", "many"],
            "not a number this flag accepts",
        ),
        (
            vec!["headless", "demo", "--project", "."],
            "name a sample or pass --project, not both",
        ),
    ] {
        let error = go(&words, dir).expect_err("refused");
        assert!(error.0.contains(expected), "{words:?}: {error}");
    }
}

#[test]
fn a_build_failure_stops_a_run_before_it_starts() {
    let dir = scratch("headless-build-fail");
    game(&dir, "broken");
    fs::write(dir.join("src/main.rs"), "fn main() { missing(); }\n").expect("source");
    let outcome = go(&["headless"], &dir).expect("cargo runs");
    assert!(!outcome.ok);
    assert_eq!(text(&outcome, "stage"), "build");
    assert!(number(&outcome, "errors") >= 1);
    assert!(outcome.text.contains("build failed"), "{}", outcome.text);
    assert!(outcome.field("stderr_tail").is_none());

    // The same for a failure before the compiler: the stderr is kept.
    fs::write(
        dir.join("Cargo.toml"),
        manifest(
            &dir,
            "broken",
            "[dependencies]\nrenew-no-such-crate-anywhere = \"1\"\n",
        ),
    )
    .expect("manifest");
    let outcome = go(&["headless"], &dir).expect("cargo runs");
    assert!(!outcome.ok);
    assert!(text(&outcome, "stderr_tail").contains("renew-no-such-crate-anywhere"));
    assert!(
        outcome.text.contains("run `cargo fetch`"),
        "{}",
        outcome.text
    );
}

#[test]
fn several_binaries_and_no_obvious_one_is_an_error() {
    let dir = scratch("headless-two-bins");
    game(&dir, "pkg");
    fs::write(
        dir.join("Cargo.toml"),
        manifest(&dir, "pkg",
            "[[bin]]\nname = \"first\"\npath = \"src/main.rs\"\n\n[[bin]]\nname = \"second\"\npath = \"src/main.rs\"\n",
        ),
    )
    .expect("manifest");
    let error = go(&["headless"], &dir).expect_err("ambiguous");
    assert!(
        error
            .0
            .contains("produced no single binary to run (found: first, second)")
            || error
                .0
                .contains("produced no single binary to run (found: second, first)"),
        "{error}"
    );
}

fn shot_writes_and_returns_the_picture(dir: &Path) {
    reset(dir);
    let out = dir.join("pictures/frame.png");
    let outcome = go(
        &[
            "shot",
            "--out",
            &out.display().to_string(),
            "--ticks",
            "12",
            "--size",
            "320x180",
            "--seed",
            "9",
        ],
        dir,
    )
    .expect("captures");
    assert!(outcome.ok, "{}", outcome.text);
    assert!(out.is_file());
    let png = outcome.png.as_ref().expect("the picture comes back");
    assert_eq!(png, &fs::read(&out).expect("file"));
    assert_eq!(number(&outcome, "width"), 1);
    assert_eq!(number(&outcome, "height"), 1);
    assert_eq!(number(&outcome, "bytes"), 70);
    assert_eq!(number(&outcome, "ticks"), 12);
    assert_eq!(text(&outcome, "mode"), "shot");
    assert!(outcome.text.contains("wrote"), "{}", outcome.text);
}

fn shot_refuses_what_it_cannot_trust(dir: &Path) {
    reset(dir);
    let out = dir.join("frame.png");
    let out_text = out.display().to_string();

    let error = go(&["shot", "--out", &out_text, "--size", "9000x10"], dir).expect_err("big");
    assert!(error.0.contains("at most 8192 pixels"), "{error}");
    let error = go(&["shot", "--out", &out_text, "--size", "wide"], dir).expect_err("bad");
    assert!(error.0.contains("expected WIDTHxHEIGHT"), "{error}");

    // A run that exits cleanly but writes nothing is an error, and a stale
    // picture from an earlier run does not stand in for it.
    fs::write(&out, b"stale").expect("stale picture");
    fs::write(dir.join("mode.txt"), "noshot").expect("mode");
    let error = go(&["shot", "--out", &out_text], dir).expect_err("nothing written");
    assert!(error.0.contains("cannot be read"), "{error}");
    assert!(!out.exists(), "the stale picture was left in place");

    fs::write(dir.join("mode.txt"), "badpng").expect("mode");
    let error = go(&["shot", "--out", &out_text], dir).expect_err("not a picture");
    assert!(error.0.contains("is not a readable PNG"), "{error}");

    fs::write(dir.join("mode.txt"), "fail").expect("mode");
    let outcome = go(&["shot", "--out", &out_text], dir).expect("runs");
    assert!(!outcome.ok);
    assert_eq!(text(&outcome, "stage"), "capture");
}

#[test]
fn a_shot_of_a_project_that_does_not_build_names_the_stage() {
    let dir = scratch("shot-build-fail");
    game(&dir, "fakegame");
    fs::write(
        dir.join("src/main.rs"),
        "fn main() { nope(); }
",
    )
    .expect("source");
    let out = dir.join("frame.png").display().to_string();
    let outcome = go(&["shot", "--out", &out], &dir).expect("cargo runs");
    assert!(!outcome.ok);
    assert_eq!(text(&outcome, "stage"), "build");
}

/// A workspace the tool takes for an engine checkout, with one sample.
fn engine_with_a_sample(dir: &Path) {
    fs::create_dir_all(dir.join("samples/demo/src")).expect("sample dir");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"samples/demo\"]\nresolver = \"2\"\n\n\
         [workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    fs::write(
        dir.join("samples/demo/Cargo.toml"),
        "[package]\nname = \"renew-sample-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [[bin]]\nname = \"demo\"\npath = \"src/main.rs\"\n",
    )
    .expect("sample manifest");
    fs::write(dir.join("samples/demo/src/main.rs"), GAME).expect("sample source");
}

#[test]
fn a_sample_runs_from_the_engine_checkout() {
    let dir = scratch("sample");
    engine_with_a_sample(&dir);
    let outcome = go(&["headless", "demo", "--ticks", "3"], &dir).expect("runs");
    assert!(outcome.ok, "{}", outcome.text);
    assert_eq!(text(&outcome, "target"), "sample demo");
    assert_eq!(number(&outcome, "ticks"), 3);

    let error = go(&["headless", "nosuch"], &dir).expect_err("unknown sample");
    assert!(
        error.0.contains("unknown sample `nosuch`") && error.0.contains("demo"),
        "{error}"
    );
}

#[test]
fn a_sample_needs_an_engine_checkout() {
    let dir = scratch("sample-no-engine");
    let mut lonely = context(&dir, true);
    lonely.engine = Some(dir.join("not-an-engine"));
    let error =
        tasks::run(&parse(&["headless", "demo"]), &lonely, &mut Quiet).expect_err("no engine");
    assert!(error.0.contains("none was found"), "{error}");
}

#[test]
fn a_broken_metadata_document_is_reported() {
    // A workspace that declares itself an engine but whose manifest cargo
    // cannot read: `cargo metadata` fails and says why.
    let dir = scratch("sample-bad-metadata");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"missing\"]\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("manifest");
    let error = go(&["headless", "demo"], &dir).expect_err("metadata fails");
    assert!(error.0.contains("cargo metadata"), "{error}");
}

fn a_cancelled_run_is_killed_and_progress_is_reported(dir: &Path) {
    struct Impatient {
        lines: Vec<String>,
    }
    impl Observer for Impatient {
        fn progress(&mut self, message: &str) {
            self.lines.push(message.to_string());
        }
        fn cancelled(&self) -> bool {
            // Let the build finish, stop the run.
            self.lines
                .iter()
                .any(|line| line.starts_with("headless run"))
        }
    }

    reset(dir);
    fs::write(dir.join("mode.txt"), "sleep").expect("mode");
    let mut observer = Impatient { lines: Vec::new() };
    let started = std::time::Instant::now();
    let outcome = tasks::run(&parse(&["headless"]), &context(dir, true), &mut observer)
        .expect("cargo and the game start");
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "the sixty-second game was waited out"
    );
    assert!(
        observer
            .lines
            .iter()
            .any(|line| line.starts_with("building ")),
        "{:?}",
        observer.lines
    );
    assert!(!outcome.ok);
    assert_eq!(text(&outcome, "stage"), "headless");
    assert_eq!(text(&outcome, "ending"), "cancelled");
}

fn a_noisy_failing_run_keeps_only_the_end_of_its_output(dir: &Path) {
    reset(dir);
    fs::write(dir.join("mode.txt"), "noisy").expect("mode");
    let outcome = go(&["headless"], dir).expect("runs");
    assert!(!outcome.ok);
    let tail = text(&outcome, "output_tail");
    assert!(tail.starts_with('\u{2026}'), "the cut is marked");
    assert!(tail.len() <= 8000 + 4, "{}", tail.len());
    assert!(
        tail.trim_end().ends_with('\u{e9}'),
        "it is the end that is kept"
    );
}

#[test]
fn a_manifest_without_a_package_table_still_names_its_program() {
    let dir = scratch("dotted");
    fs::create_dir_all(dir.join("src")).expect("src");
    let name = unique(&dir, "dotted");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "package.name = \"{name}\"\npackage.version = \"0.1.0\"\npackage.edition = \"2021\"\n\n[workspace]\n"
        ),
    )
    .expect("manifest");
    fs::write(dir.join("src/main.rs"), GAME).expect("source");
    let outcome = go(&["headless", "--project", ".", "--ticks", "2"], &dir).expect("runs");
    assert!(outcome.ok, "{}", outcome.text);
    assert_eq!(number(&outcome, "ticks"), 2);
    assert_eq!(
        number(&outcome, "frames"),
        0,
        "a report without the field reads as zero"
    );
}

#[test]
fn offline_test_runs_say_why_a_missing_dependency_failed() {
    let dir = scratch("offline-test");
    game(&dir, "fakegame");
    fs::write(
        dir.join("Cargo.toml"),
        manifest(
            &dir,
            "fakegame",
            "[dependencies]\nrenew-no-such-crate-anywhere = \"1\"\n",
        ),
    )
    .expect("manifest");
    let outcome = go(&["project-test"], &dir).expect("cargo runs");
    assert!(!outcome.ok);
    assert!(
        outcome.text.contains("run `cargo fetch`"),
        "{}",
        outcome.text
    );
}

#[test]
fn a_picture_cannot_be_written_somewhere_that_is_not_a_directory() {
    let dir = scratch("shot-parent");
    game(&dir, "fakegame");
    fs::write(dir.join("occupied"), "a file").expect("file");
    let out = dir.join("occupied/frame.png").display().to_string();
    let error = go(&["shot", "--out", &out], &dir).expect_err("no directory can be made");
    assert!(error.0.contains("cannot create"), "{error}");
}

/// Put the game back to its well-behaved self.
fn reset(dir: &Path) {
    let _ = fs::remove_file(dir.join("mode.txt"));
    let _ = fs::remove_file(dir.join("count.txt"));
}

/// One project, built once, taken through everything a game goes through:
/// checked, built, run headless in each way it can go, captured, and
/// cancelled. The sections share the compiled program, which is most of
/// the cost.
#[test]
fn a_game_project_is_checked_built_run_captured_and_cancelled() {
    let dir = scratch("game");
    game(&dir, "fakegame");
    compile_reports_diagnostics_and_executables(&dir);
    compile_finds_the_project_above_the_working_directory(&dir);
    the_timeout_flag_is_checked(&dir);
    headless_runs_report_the_digest(&dir);
    differing_digests_fail_the_comparison(&dir);
    a_game_that_fails_or_stays_silent_is_a_failed_run(&dir);
    headless_flags_are_checked(&dir);
    shot_writes_and_returns_the_picture(&dir);
    shot_refuses_what_it_cannot_trust(&dir);
    a_noisy_failing_run_keeps_only_the_end_of_its_output(&dir);
    a_cancelled_run_is_killed_and_progress_is_reported(&dir);
}
