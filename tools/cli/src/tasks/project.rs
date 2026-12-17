//! Game projects: scaffolding one, compiling it, testing it, and running
//! it headless or in capture mode.
//!
//! A project is any cargo package whose binary is built on `renew-app`
//! (its run modes are `--headless`, `--shot <png>`, `--ticks N`, and
//! `--json` prints the run report). An engine sample built on the same
//! framework is driven the same way.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;

use super::process::{self, Captured, Stream};
use super::{
    Context, Observer, Outcome, TaskError, field, number, parse_number, parse_size, string,
    templates,
};
use crate::cli::Options;
use crate::json::{self, Value};
use crate::{samples, workspace};

/// The git remote a project names the engine by when no checkout is used.
pub const ENGINE_GIT: &str = "https://github.com/renew-engine/renew";

/// Diagnostics kept in a report.
const MAX_DIAGNOSTICS: usize = 50;
/// Characters kept of one diagnostic's rendered text.
const MAX_RENDERED: usize = 4000;
/// Characters kept of a run's own output in a report.
const MAX_RUN_OUTPUT: usize = 8000;

/// The engine checkout to use: the context's, else the nearest one at or
/// above the working directory (or a `renew` directory beside one of
/// those), else the checkout this tool was built from.
#[must_use]
pub fn engine_root(context: &Context) -> Option<PathBuf> {
    if let Some(engine) = &context.engine {
        return is_engine(engine).then(|| engine.clone());
    }
    let mut current = Some(context.cwd.as_path());
    while let Some(directory) = current {
        if is_engine(directory) {
            return Some(directory.to_path_buf());
        }
        let beside = directory.join("renew");
        if is_engine(&beside) {
            return Some(beside);
        }
        current = directory.parent();
    }
    let built_from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if is_engine(&built_from) {
        return built_from.canonicalize().ok().map(strip_verbatim);
    }
    None
}

/// Whether `directory` holds the engine workspace's manifest.
#[must_use]
pub fn is_engine(directory: &Path) -> bool {
    std::fs::read_to_string(directory.join("Cargo.toml"))
        .is_ok_and(|text| workspace::manifest_declares_engine(&text))
}

/// Windows' `canonicalize` answers with a `\\?\` path, which cargo
/// manifests and most tools do not read; the plain form names the same
/// directory.
#[must_use]
pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}

/// The nearest directory at or above `start` whose `Cargo.toml` declares
/// a package.
///
/// # Errors
///
/// When there is none.
pub fn find_project(start: &Path) -> Result<PathBuf, TaskError> {
    let mut current = Some(start);
    while let Some(directory) = current {
        if let Ok(text) = std::fs::read_to_string(directory.join("Cargo.toml"))
            && workspace::manifest_declares_package(&text)
        {
            return Ok(directory.to_path_buf());
        }
        current = directory.parent();
    }
    Err(TaskError::new(format!(
        "no Cargo.toml declaring a package at or above {}; pass --project <dir>",
        start.display()
    )))
}

/// The project directory a subcommand acts on.
fn project_dir(options: &Options, context: &Context) -> Result<PathBuf, TaskError> {
    match options.value("--project") {
        Some(dir) => {
            let dir = context.path(dir);
            if dir.join("Cargo.toml").is_file() {
                Ok(dir)
            } else {
                Err(TaskError::new(format!(
                    "{} has no Cargo.toml",
                    dir.display()
                )))
            }
        }
        None => find_project(&context.cwd),
    }
}

/// One compiler message, reduced to what a reader acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// `error`, `warning`, …
    pub level: String,
    /// The one-line message.
    pub message: String,
    /// Where the primary span is, when there is one.
    pub file: Option<String>,
    pub line: Option<i64>,
    pub column: Option<i64>,
    /// The compiler's own rendering, cut to a bound.
    pub rendered: String,
}

impl Diagnostic {
    fn to_json(&self) -> Value {
        Value::Object(vec![
            field("level", string(&self.level)),
            field("message", string(&self.message)),
            field("file", self.file.clone().map_or(Value::Null, Value::String)),
            field("line", self.line.map_or(Value::Null, Value::Number)),
            field("column", self.column.map_or(Value::Null, Value::Number)),
            field("rendered", string(&self.rendered)),
        ])
    }
}

/// A cargo run read through its JSON messages.
#[derive(Clone, Debug, Default)]
pub struct CargoRun {
    /// The process itself.
    pub captured: Captured,
    /// The first [`MAX_DIAGNOSTICS`] errors and warnings, errors first.
    pub diagnostics: Vec<Diagnostic>,
    /// All errors seen, kept or not.
    pub errors: usize,
    /// All warnings seen, kept or not.
    pub warnings: usize,
    /// `(target name, path)` of every executable built.
    pub executables: Vec<(String, PathBuf)>,
    /// Standard-output lines that were not cargo messages (a test
    /// harness's own output).
    pub plain: Vec<String>,
}

/// Run cargo with JSON messages in `directory`.
fn cargo(
    directory: &Path,
    arguments: &[String],
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<CargoRun, TaskError> {
    let mut command = Process::new("cargo");
    command.current_dir(directory).args(arguments);
    command.env("CARGO_TERM_COLOR", "never");
    if context.limits.offline {
        command.arg("--offline");
    }
    let mut run = CargoRun::default();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let captured = process::run(
        &mut command,
        &context.limits,
        observer,
        &mut |stream, line| match stream {
            Stream::Err => {}
            Stream::Out => {
                if !line.starts_with('{') {
                    run.plain.push(line.to_string());
                    return;
                }
                let Ok(message) = json::parse(line) else {
                    return;
                };
                match message.get("reason").and_then(Value::as_str) {
                    Some("compiler-message") => {
                        if let Some(diagnostic) = message.get("message").and_then(diagnostic) {
                            match diagnostic.level.as_str() {
                                "error" => {
                                    run.errors += 1;
                                    if errors.len() < MAX_DIAGNOSTICS {
                                        errors.push(diagnostic);
                                    }
                                }
                                "warning" => {
                                    run.warnings += 1;
                                    if warnings.len() < MAX_DIAGNOSTICS {
                                        warnings.push(diagnostic);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("compiler-artifact") => {
                        if let (Some(path), Some(name)) = (
                            message.get("executable").and_then(Value::as_str),
                            message
                                .get("target")
                                .and_then(|target| target.get("name"))
                                .and_then(Value::as_str),
                        ) {
                            let is_bin = message
                                .get("target")
                                .and_then(|target| target.get("kind"))
                                .and_then(Value::as_array)
                                .is_some_and(|kinds| {
                                    kinds.iter().any(|kind| kind.as_str() == Some("bin"))
                                });
                            // A test harness is built from the same target; it is
                            // not the program.
                            let is_test = message
                                .get("profile")
                                .and_then(|profile| profile.get("test"))
                                .and_then(Value::as_bool)
                                == Some(true);
                            if is_bin && !is_test {
                                run.executables
                                    .push((name.to_string(), PathBuf::from(path)));
                            }
                        }
                    }
                    _ => {}
                }
            }
        },
    )?;
    errors.extend(warnings);
    errors.truncate(MAX_DIAGNOSTICS);
    run.diagnostics = errors;
    run.captured = captured;
    Ok(run)
}

/// Read one `compiler-message` body.
fn diagnostic(message: &Value) -> Option<Diagnostic> {
    let level = message.get("level")?.as_str()?.to_string();
    let text = message.get("message")?.as_str()?.to_string();
    let primary = message
        .get("spans")
        .and_then(Value::as_array)
        .and_then(|spans| {
            spans
                .iter()
                .find(|span| span.get("is_primary").and_then(Value::as_bool) == Some(true))
        });
    let number_of = |span: &Value, key: &str| match span.get(key) {
        Some(Value::Number(n)) => Some(*n),
        _ => None,
    };
    let mut rendered = message
        .get("rendered")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if rendered.len() > MAX_RENDERED {
        let mut cut = MAX_RENDERED;
        while !rendered.is_char_boundary(cut) {
            cut -= 1;
        }
        rendered.truncate(cut);
        rendered.push_str("\n…");
    }
    Some(Diagnostic {
        level,
        message: text,
        file: primary
            .and_then(|span| span.get("file_name"))
            .and_then(Value::as_str)
            .map(ToString::to_string),
        line: primary.and_then(|span| number_of(span, "line_start")),
        column: primary.and_then(|span| number_of(span, "column_start")),
        rendered,
    })
}

fn diagnostics_fields(run: &CargoRun) -> Vec<(String, Value)> {
    vec![
        field("errors", number(run.errors)),
        field("warnings", number(run.warnings)),
        field(
            "diagnostics",
            Value::Array(run.diagnostics.iter().map(Diagnostic::to_json).collect()),
        ),
        field(
            "diagnostics_truncated",
            Value::Bool(run.errors + run.warnings > run.diagnostics.len()),
        ),
    ]
}

fn diagnostics_text(run: &CargoRun, text: &mut String, limit: usize) {
    for diagnostic in run.diagnostics.iter().take(limit) {
        if diagnostic.rendered.is_empty() {
            let _ = writeln!(text, "{}: {}", diagnostic.level, diagnostic.message);
        } else {
            let _ = writeln!(text, "{}", diagnostic.rendered.trim_end());
        }
    }
    let shown = run.diagnostics.len().min(limit);
    let total = run.errors + run.warnings;
    if total > shown {
        let _ = writeln!(text, "({} more not shown)", total - shown);
    }
}

/// The last `limit` characters of `text`.
fn tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// When a failed offline build failed for want of a download, say so.
fn offline_hint(run: &CargoRun, context: &Context) -> Option<String> {
    (context.limits.offline
        && !run.captured.success()
        && (run.captured.stderr.contains("offline") || run.captured.stderr.contains("--offline")))
    .then(|| {
        "cargo ran offline and needed something it has not downloaded; run `cargo fetch` in the \
         project once, with network access"
            .to_string()
    })
}

fn timeout_secs(options: &Options, context: &Context) -> Result<Context, TaskError> {
    let mut context = context.clone();
    if let Some(text) = options.value("--timeout") {
        let secs: u64 = parse_number(Some(text), "--timeout", 0)?;
        if secs == 0 {
            return Err(TaskError::new("--timeout must be at least 1 second"));
        }
        context.limits.timeout = std::time::Duration::from_secs(secs);
    }
    Ok(context)
}

/// `renew compile`: `cargo check` or `cargo build`, diagnostics summarised.
///
/// # Errors
///
/// When the project cannot be found or cargo cannot start.
pub fn compile(
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Outcome, TaskError> {
    let context = timeout_secs(options, context)?;
    let root = project_dir(options, &context)?;
    let check = options.switch("--check");
    let release = options.switch("--release");
    let mut arguments = vec![
        if check { "check" } else { "build" }.to_string(),
        "--message-format=json".to_string(),
        "--all-targets".to_string(),
    ];
    if release {
        arguments.push("--release".to_string());
    }
    let run = cargo(&root, &arguments, &context, observer)?;
    let ok = run.captured.success() && run.errors == 0;
    let verb = if check { "check" } else { "build" };
    let mut text = String::new();
    diagnostics_text(&run, &mut text, 20);
    let _ = writeln!(
        text,
        "{verb} {}: {} errors, {} warnings ({})",
        if ok { "succeeded" } else { "failed" },
        run.errors,
        run.warnings,
        run.captured.ending()
    );
    if let Some(hint) = offline_hint(&run, &context) {
        let _ = writeln!(text, "{hint}");
    }
    if !ok && run.errors == 0 {
        let _ = writeln!(text, "{}", tail(&run.captured.stderr, 2000));
    }
    let mut fields = vec![
        field("project", string(root.display().to_string())),
        field("verb", string(verb)),
        field("succeeded", Value::Bool(ok)),
        field("ending", string(run.captured.ending())),
    ];
    fields.extend(diagnostics_fields(&run));
    fields.push(field(
        "executables",
        Value::Array(
            run.executables
                .iter()
                .map(|(name, path)| {
                    Value::Object(vec![
                        field("name", string(name)),
                        field("path", string(path.display().to_string())),
                    ])
                })
                .collect(),
        ),
    ));
    if !ok && run.errors == 0 {
        fields.push(field(
            "stderr_tail",
            string(tail(&run.captured.stderr, 4000)),
        ));
    }
    Ok(Outcome {
        ok,
        text,
        fields,
        png: None,
    })
}

/// `renew project-test`: `cargo test`, results summarised.
///
/// # Errors
///
/// When the project cannot be found or cargo cannot start.
pub fn test(
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Outcome, TaskError> {
    let context = timeout_secs(options, context)?;
    let root = project_dir(options, &context)?;
    let mut arguments = vec![
        "test".to_string(),
        "--message-format=json".to_string(),
        "--no-fail-fast".to_string(),
    ];
    if let Some(filter) = options.value("--filter") {
        arguments.push(filter.to_string());
    }
    let run = cargo(&root, &arguments, &context, observer)?;
    let mut passed = 0_u64;
    let mut failed = 0_u64;
    let mut ignored = 0_u64;
    let mut failures = Vec::new();
    for line in &run.plain {
        if let Some(rest) = line.strip_prefix("test result: ") {
            for part in rest.split(';') {
                let part = part
                    .trim()
                    .trim_start_matches("ok. ")
                    .trim_start_matches("FAILED. ");
                let mut words = part.split_whitespace();
                let (Some(count), Some(kind)) = (words.next(), words.next()) else {
                    continue;
                };
                let count: u64 = count.parse().unwrap_or(0);
                match kind {
                    "passed" => passed += count,
                    "failed" => failed += count,
                    "ignored" => ignored += count,
                    _ => {}
                }
            }
        } else if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|rest| rest.strip_suffix(" ... FAILED"))
            && failures.len() < 100
        {
            failures.push(name.to_string());
        }
    }
    let ok = run.captured.success() && run.errors == 0 && failed == 0;
    let mut text = String::new();
    diagnostics_text(&run, &mut text, 10);
    for name in &failures {
        let _ = writeln!(text, "FAILED {name}");
    }
    let _ = writeln!(
        text,
        "tests {}: {passed} passed, {failed} failed, {ignored} ignored ({})",
        if ok { "passed" } else { "failed" },
        run.captured.ending()
    );
    if let Some(hint) = offline_hint(&run, &context) {
        let _ = writeln!(text, "{hint}");
    }
    let mut fields = vec![
        field("project", string(root.display().to_string())),
        field("succeeded", Value::Bool(ok)),
        field(
            "passed",
            Value::Number(i64::try_from(passed).unwrap_or(i64::MAX)),
        ),
        field(
            "failed",
            Value::Number(i64::try_from(failed).unwrap_or(i64::MAX)),
        ),
        field(
            "ignored",
            Value::Number(i64::try_from(ignored).unwrap_or(i64::MAX)),
        ),
        field(
            "failures",
            Value::Array(failures.iter().map(string).collect()),
        ),
        field("ending", string(run.captured.ending())),
    ];
    fields.extend(diagnostics_fields(&run));
    if !ok {
        fields.push(field(
            "output_tail",
            string(tail(&run.plain.join("\n"), MAX_RUN_OUTPUT)),
        ));
    }
    Ok(Outcome {
        ok,
        text,
        fields,
        png: None,
    })
}

/// What `headless` and `shot` build and run.
#[derive(Clone, Debug)]
struct Target {
    /// Where cargo runs.
    directory: PathBuf,
    /// Extra cargo arguments selecting the binary.
    select: Vec<String>,
    /// The binary's target name, when known in advance.
    bin: Option<String>,
    /// What to call it in a report.
    label: String,
}

fn resolve_target(
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Target, TaskError> {
    let Some(sample) = options.positional.as_deref() else {
        let root = project_dir(options, context)?;
        return Ok(Target {
            label: root.display().to_string(),
            directory: root,
            select: Vec::new(),
            bin: None,
        });
    };
    if options.value("--project").is_some() {
        return Err(TaskError::new("name a sample or pass --project, not both"));
    }
    let engine = engine_root(context).ok_or_else(|| {
        TaskError::new("a sample runs from the engine checkout, and none was found")
    })?;
    let metadata = cargo_metadata(&engine, context, observer)?;
    let known = samples::from_metadata(&metadata).map_err(TaskError::new)?;
    let found = samples::find(&known, sample)
        .ok_or_else(|| TaskError::new(samples::unknown(sample, &known)))?;
    Ok(Target {
        directory: engine,
        select: vec![
            "-p".to_string(),
            found.package.clone(),
            "--bin".to_string(),
            found.name.clone(),
        ],
        bin: Some(found.name.clone()),
        label: format!("sample {}", found.name),
    })
}

fn cargo_metadata(
    root: &Path,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Value, TaskError> {
    let mut command = Process::new("cargo");
    command
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--no-deps"]);
    let limits = super::Limits {
        output_bytes: 64 << 20,
        ..context.limits
    };
    let captured = process::run(&mut command, &limits, observer, &mut |_, _| {})?;
    if !captured.success() {
        return Err(TaskError::new(format!(
            "cargo metadata {}: {}",
            captured.ending(),
            tail(&captured.stderr, 2000)
        )));
    }
    json::parse(&captured.stdout)
        .map_err(|error| TaskError::new(format!("cargo metadata: {error}")))
}

/// Build the target and return the executable.
fn build_target(
    target: &Target,
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Result<PathBuf, Outcome>, TaskError> {
    let mut arguments = vec!["build".to_string(), "--message-format=json".to_string()];
    arguments.extend(target.select.iter().cloned());
    for features in options.values_of("--features") {
        arguments.push("--features".to_string());
        arguments.push(features.to_string());
    }
    observer.progress(&format!("building {}", target.label));
    let run = cargo(&target.directory, &arguments, context, observer)?;
    if !run.captured.success() || run.errors > 0 {
        let mut text = String::new();
        diagnostics_text(&run, &mut text, 20);
        let _ = writeln!(
            text,
            "build failed: {} errors ({})",
            run.errors,
            run.captured.ending()
        );
        if let Some(hint) = offline_hint(&run, context) {
            let _ = writeln!(text, "{hint}");
        }
        let mut fields = vec![
            field("target", string(&target.label)),
            field("stage", string("build")),
            field("ending", string(run.captured.ending())),
        ];
        fields.extend(diagnostics_fields(&run));
        if run.errors == 0 {
            let detail = tail(&run.captured.stderr, 4000);
            let _ = writeln!(text, "{detail}");
            fields.push(field("stderr_tail", string(detail)));
        }
        return Ok(Err(Outcome {
            ok: false,
            text,
            fields,
            png: None,
        }));
    }
    let chosen = if let Some(bin) = &target.bin {
        run.executables.iter().find(|(name, _)| name == bin)
    } else {
        let package = package_name(&target.directory);
        run.executables
            .iter()
            .find(|(name, _)| Some(name.as_str()) == package.as_deref())
            .or_else(|| (run.executables.len() == 1).then(|| &run.executables[0]))
    };
    match chosen {
        Some((_, path)) => Ok(Ok(path.clone())),
        None => Err(TaskError::new(format!(
            "the build of {} produced no single binary to run (found: {})",
            target.label,
            run.executables
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// `[package] name = "…"` of the manifest in `directory`.
fn package_name(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join("Cargo.toml")).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = line.strip_prefix("name")
            && let Some(value) = rest.trim_start().strip_prefix('=')
        {
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// The run report a `renew-app` binary prints with `--json`.
#[derive(Clone, Debug, Default)]
pub struct RunReport {
    pub mode: String,
    pub ticks: i64,
    pub frames: i64,
    pub seed: i64,
    pub digest: String,
    pub wall_nanos: i64,
    pub shots: Vec<String>,
}

fn run_report(stdout: &str) -> Option<RunReport> {
    for line in stdout.lines().rev() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(value) = json::parse(line) else {
            continue;
        };
        let Some(digest) = value.get("digest").and_then(Value::as_str) else {
            continue;
        };
        let int = |key: &str| match value.get(key) {
            Some(Value::Number(n)) => *n,
            _ => 0,
        };
        return Some(RunReport {
            mode: value
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            ticks: int("ticks"),
            frames: int("frames"),
            seed: int("seed"),
            digest: digest.to_string(),
            wall_nanos: int("wall_nanos"),
            shots: value
                .get("shots")
                .and_then(Value::as_array)
                .map(|shots| {
                    shots
                        .iter()
                        .filter_map(|shot| shot.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    None
}

/// Run a built binary once.
fn run_binary(
    executable: &Path,
    directory: &Path,
    arguments: &[String],
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<(Captured, Option<RunReport>), TaskError> {
    let mut command = Process::new(executable);
    command.current_dir(directory).args(arguments);
    let limits = super::Limits {
        output_bytes: context.limits.output_bytes.min(4 << 20),
        ..context.limits
    };
    let captured = process::run(&mut command, &limits, observer, &mut |_, _| {})?;
    let report = run_report(&captured.stdout);
    Ok((captured, report))
}

fn report_fields(report: &RunReport) -> Vec<(String, Value)> {
    vec![
        field("mode", string(&report.mode)),
        field("ticks", Value::Number(report.ticks)),
        field("frames", Value::Number(report.frames)),
        field("seed", Value::Number(report.seed)),
        field("digest", string(&report.digest)),
        field("wall_ms", Value::Number(report.wall_nanos / 1_000_000)),
    ]
}

fn run_failure(target: &Target, stage: &str, captured: &Captured) -> Outcome {
    let output = tail(
        &format!("{}{}", captured.stdout, captured.stderr),
        MAX_RUN_OUTPUT,
    );
    Outcome {
        ok: false,
        text: format!(
            "{stage} run of {} {}\n{output}\n",
            target.label,
            captured.ending()
        ),
        fields: vec![
            field("target", string(&target.label)),
            field("stage", string(stage)),
            field("ending", string(captured.ending())),
            field("output_tail", string(output)),
        ],
        png: None,
    }
}

/// `renew headless`: build, run headless for N ticks, report the digest;
/// with `--repeat`, run several times and compare.
///
/// # Errors
///
/// When the target cannot be found or a process cannot start.
pub fn headless(
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Outcome, TaskError> {
    let context = timeout_secs(options, context)?;
    let ticks: u64 = parse_number(options.value("--ticks"), "--ticks", 600)?;
    let repeat: u32 = parse_number(options.value("--repeat"), "--repeat", 1)?;
    if !(1..=16).contains(&repeat) {
        return Err(TaskError::new("--repeat takes 1 to 16"));
    }
    let target = resolve_target(options, &context, observer)?;
    let executable = match build_target(&target, options, &context, observer)? {
        Ok(executable) => executable,
        Err(failed) => return Ok(failed),
    };
    let mut arguments = vec![
        "--headless".to_string(),
        "--ticks".to_string(),
        ticks.to_string(),
        "--json".to_string(),
    ];
    if let Some(seed) = options.value("--seed") {
        arguments.extend(["--seed".to_string(), seed.to_string()]);
    }
    let mut reports = Vec::new();
    let mut last_output = String::new();
    for index in 0..repeat {
        observer.progress(&format!("headless run {} of {repeat}", index + 1));
        let (captured, report) = run_binary(
            &executable,
            &target.directory,
            &arguments,
            &context,
            observer,
        )?;
        let Some(report) = report.filter(|_| captured.success()) else {
            return Ok(run_failure(&target, "headless", &captured));
        };
        last_output.clone_from(&captured.stdout);
        reports.push(report);
    }
    let digests: Vec<&str> = reports
        .iter()
        .map(|report| report.digest.as_str())
        .collect();
    let agree = digests.windows(2).all(|pair| pair[0] == pair[1]);
    let Some(first) = reports.first() else {
        return Err(TaskError::new("no run happened"));
    };
    let mut text = format!(
        "{}: {} ticks headless, digest {}\n",
        target.label, first.ticks, first.digest
    );
    if repeat > 1 {
        let _ = writeln!(
            text,
            "{repeat} runs: digests {}",
            if agree { "all agree" } else { "DIFFER" }
        );
        if !agree {
            let _ = writeln!(text, "  {}", digests.join("\n  "));
        }
    }
    let mut fields = vec![field("target", string(&target.label))];
    fields.extend(report_fields(first));
    fields.push(field("runs", Value::Number(i64::from(repeat))));
    fields.push(field(
        "digests",
        Value::Array(digests.iter().map(|digest| string(*digest)).collect()),
    ));
    fields.push(field("deterministic", Value::Bool(agree)));
    let game_output: String = last_output
        .lines()
        .filter(|line| !line.trim_start().starts_with('{'))
        .collect::<Vec<_>>()
        .join("\n");
    fields.push(field(
        "output_tail",
        string(tail(&game_output, MAX_RUN_OUTPUT)),
    ));
    Ok(Outcome {
        ok: agree,
        text,
        fields,
        png: None,
    })
}

/// `renew shot`: build, run in capture mode, write the PNG.
///
/// # Errors
///
/// When the target cannot be found, a process cannot start, or the PNG
/// the run claims to have written cannot be read back.
pub fn shot(
    options: &Options,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Outcome, TaskError> {
    let context = timeout_secs(options, context)?;
    let out = context.path(options.value("--out").unwrap_or_default());
    let ticks: u64 = parse_number(options.value("--ticks"), "--ticks", 120)?;
    let (width, height) = parse_size(options.value("--size").unwrap_or("1280x720"), "--size")?;
    if width > 8192 || height > 8192 {
        return Err(TaskError::new("--size: at most 8192 pixels a side"));
    }
    let target = resolve_target(options, &context, observer)?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            TaskError::new(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let executable = match build_target(&target, options, &context, observer)? {
        Ok(executable) => executable,
        Err(failed) => return Ok(failed),
    };
    let mut arguments = vec![
        "--shot".to_string(),
        out.display().to_string(),
        "--ticks".to_string(),
        ticks.to_string(),
        "--size".to_string(),
        format!("{width}x{height}"),
        "--json".to_string(),
    ];
    if let Some(seed) = options.value("--seed") {
        arguments.extend(["--seed".to_string(), seed.to_string()]);
    }
    // A stale picture from an earlier run must not pass for this one.
    let _ = std::fs::remove_file(&out);
    observer.progress(&format!("capturing {}", target.label));
    let (captured, report) = run_binary(
        &executable,
        &target.directory,
        &arguments,
        &context,
        observer,
    )?;
    let Some(report) = report.filter(|_| captured.success()) else {
        return Ok(run_failure(&target, "capture", &captured));
    };
    let png = std::fs::read(&out).map_err(|error| {
        TaskError::new(format!(
            "the run reported success but {} cannot be read: {error}",
            out.display()
        ))
    })?;
    let probe = renew_png::read::probe(&png).map_err(|error| {
        TaskError::new(format!(
            "{} is not a readable PNG: {error:?}",
            out.display()
        ))
    })?;
    let text = format!(
        "{}: wrote {} ({}x{}) at tick {}, digest {}\n",
        target.label,
        out.display(),
        probe.width,
        probe.height,
        report.ticks,
        report.digest
    );
    let mut fields = vec![
        field("target", string(&target.label)),
        field("out", string(out.display().to_string())),
        field("width", Value::Number(i64::from(probe.width))),
        field("height", Value::Number(i64::from(probe.height))),
        field("bytes", number(png.len())),
    ];
    fields.extend(report_fields(&report));
    Ok(Outcome {
        ok: true,
        text,
        fields,
        png: Some(png),
    })
}

/// How a new project names the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineSource {
    /// Path dependencies on this checkout.
    Path(PathBuf),
    /// The git remote at this tag or commit.
    Git(String),
}

impl EngineSource {
    /// The dependency source for the crate at `relative` inside the
    /// engine (`crates/app`), as TOML inline-table keys.
    #[must_use]
    pub fn dependency(&self, relative: &str) -> String {
        match self {
            Self::Path(root) => {
                let path = root.join(relative);
                format!("path = \"{}\"", toml_path(&path))
            }
            Self::Git(rev) => {
                if rev.len() >= 7 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
                    format!("git = \"{ENGINE_GIT}\", rev = \"{rev}\"")
                } else {
                    format!("git = \"{ENGINE_GIT}\", tag = \"{rev}\"")
                }
            }
        }
    }
}

/// A path as a TOML string body: forward slashes, quotes escaped.
fn toml_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "/")
        .replace('"', "\\\"")
}

/// Whether `name` is a package name cargo accepts and a file system takes
/// as a directory name everywhere.
fn valid_name(name: &str) -> bool {
    let reserved = [
        "con",
        "prn",
        "aux",
        "nul",
        "com1",
        "com2",
        "com3",
        "com4",
        "lpt1",
        "lpt2",
        "lpt3",
        "test",
        "core",
        "std",
        "alloc",
        "proc_macro",
        "self",
        "crate",
        "super",
    ];
    !name.is_empty()
        && name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !reserved.contains(&name.to_ascii_lowercase().as_str())
}

/// `renew new`: instantiate a template.
///
/// # Errors
///
/// When the name is not a valid package name, the template is unknown,
/// the target directory exists and is not empty, `--engine path` has no
/// checkout to point at, or a file cannot be written.
pub fn new_project(options: &Options, context: &Context) -> Result<Outcome, TaskError> {
    let name = options.positional.as_deref().unwrap_or_default();
    if !valid_name(name) {
        return Err(TaskError::new(format!(
            "`{name}` is not a usable project name: letters, digits, `-` and `_`, starting with \
             a letter, at most 64 characters, and not a reserved word"
        )));
    }
    let template_name = options.value("--template").unwrap_or("3d");
    let template = templates::find(template_name).ok_or_else(|| {
        TaskError::new(format!(
            "no template `{template_name}`; the templates are {}",
            templates::names().join(", ")
        ))
    })?;
    let parent = options
        .value("--path")
        .map_or_else(|| context.cwd.clone(), |path| context.path(path));
    let directory = parent.join(name);
    if directory.exists() {
        let empty = std::fs::read_dir(&directory).is_ok_and(|mut entries| entries.next().is_none());
        if !empty {
            return Err(TaskError::new(format!(
                "{} exists and is not empty; nothing was written",
                directory.display()
            )));
        }
    }
    let engine = match options.value("--engine") {
        Some("git") => EngineSource::Git(options.value("--rev").map_or_else(
            || format!("v{}", env!("CARGO_PKG_VERSION")),
            ToString::to_string,
        )),
        Some("path") | None => match engine_root(context) {
            Some(root) => EngineSource::Path(root),
            None if options.value("--engine").is_some() => {
                return Err(TaskError::new(
                    "--engine path: no engine checkout was found here, beside here, or where \
                     this tool was built",
                ));
            }
            None => EngineSource::Git(format!("v{}", env!("CARGO_PKG_VERSION"))),
        },
        Some(other) => {
            return Err(TaskError::new(format!(
                "--engine {other}: the choices are path and git"
            )));
        }
    };
    if options.value("--rev").is_some() && !matches!(engine, EngineSource::Git(_)) {
        return Err(TaskError::new("--rev goes with --engine git"));
    }
    let files = templates::render(template, name, &engine);
    let mut written = Vec::new();
    for (relative, contents) in &files {
        let path = directory.join(relative);
        super::write_file(&path, contents.as_bytes())?;
        written.push((*relative).to_string());
    }
    let engine_text = match &engine {
        EngineSource::Path(root) => format!("path dependencies on {}", root.display()),
        EngineSource::Git(rev) => format!("{ENGINE_GIT} at {rev}"),
    };
    let text = format!(
        "created {} from the `{}` template ({} files); engine: {engine_text}\n\
         next: cd {} && cargo run -- --headless --ticks 600\n",
        directory.display(),
        template.name,
        written.len(),
        directory.display()
    );
    let fields = vec![
        field("project", string(directory.display().to_string())),
        field("template", string(template.name)),
        field(
            "engine",
            Value::Object(match &engine {
                EngineSource::Path(root) => vec![
                    field("kind", string("path")),
                    field("root", string(root.display().to_string())),
                ],
                EngineSource::Git(rev) => vec![
                    field("kind", string("git")),
                    field("url", string(ENGINE_GIT)),
                    field("rev", string(rev)),
                ],
            }),
        ),
        field("files", Value::Array(written.iter().map(string).collect())),
    ];
    Ok(Outcome::ok(text, fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_cargo_and_the_file_system() {
        for good in ["game", "my-game", "Game_2"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "2game", "my game", "../x", "con", "a/b", "test"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_compiler_message_reduces_to_its_primary_span() {
        let message = json::parse(
            r#"{"level":"error","message":"mismatched types","rendered":"error[E0308]: mismatched types\n","spans":[{"file_name":"src/main.rs","line_start":4,"column_start":9,"is_primary":true}]}"#,
        )
        .expect("valid");
        let diagnostic = diagnostic(&message).expect("a diagnostic");
        assert_eq!(diagnostic.level, "error");
        assert_eq!(diagnostic.file.as_deref(), Some("src/main.rs"));
        assert_eq!(diagnostic.line, Some(4));
        assert_eq!(diagnostic.column, Some(9));
    }

    #[test]
    fn the_run_report_is_the_last_json_line_with_a_digest() {
        let out = "hello\n{\"schema_version\":1,\"name\":\"g\",\"mode\":\"headless\",\"ticks\":60,\"frames\":60,\"frames_drawn\":0,\"dropped_ticks\":0,\"seed\":0,\"digest\":\"00000000000000ff\",\"sim_nanos\":1,\"wall_nanos\":2000000,\"shots\":[],\"recorded\":null}\n";
        let report = run_report(out).expect("a report");
        assert_eq!(report.digest, "00000000000000ff");
        assert_eq!(report.ticks, 60);
        assert_eq!(report.mode, "headless");
    }

    #[test]
    fn a_git_engine_pins_a_tag_or_a_commit() {
        assert_eq!(
            EngineSource::Git("v0.2.0".to_string()).dependency("crates/app"),
            format!("git = \"{ENGINE_GIT}\", tag = \"v0.2.0\"")
        );
        assert_eq!(
            EngineSource::Git("91ba705".to_string()).dependency("crates/app"),
            format!("git = \"{ENGINE_GIT}\", rev = \"91ba705\"")
        );
        assert_eq!(
            EngineSource::Path(PathBuf::from("C:\\e\\renew")).dependency("crates/app"),
            "path = \"C:/e/renew/crates/app\""
        );
    }
}
