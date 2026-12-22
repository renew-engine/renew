//! The `renew` binary's task, pack and import subcommands, and
//! `determinism --emit`, end to end: exit codes and what reaches the two
//! output streams in text and JSON form.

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
use std::process::{Command, Output};
use std::sync::OnceLock;

use renew_cli::json::{self, Value};

fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("main-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn run_in(directory: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_renew"))
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("the binary starts")
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The single JSON document a `--json` run printed.
fn document(output: &Output) -> Value {
    let text = out(output);
    assert_eq!(
        text.trim().lines().count(),
        1,
        "--json prints exactly one document: {text}"
    );
    json::parse(text.trim()).unwrap_or_else(|error| panic!("{error:?}: {text}"))
}

fn status(document: &Value) -> &str {
    document
        .get("status")
        .and_then(Value::as_str)
        .expect("a status")
}

/// A 16-bit-per-channel-free tiny WAV: eight 8-bit mono frames.
fn wav() -> Vec<u8> {
    let mut body = b"WAVE".to_vec();
    let mut format = Vec::new();
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&8000_u32.to_le_bytes());
    format.extend_from_slice(&8000_u32.to_le_bytes());
    format.extend_from_slice(&1_u16.to_le_bytes());
    format.extend_from_slice(&8_u16.to_le_bytes());
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(format.len() as u32).to_le_bytes());
    body.extend_from_slice(&format);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&8_u32.to_le_bytes());
    body.extend_from_slice(&[128, 140, 150, 140, 128, 110, 100, 110]);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    file
}

#[test]
fn a_task_prints_its_summary_or_one_json_document() {
    let dir = scratch("tasks");
    fs::write(dir.join("a.wav"), wav()).expect("wav");

    let text = run_in(&dir, &["audio-info", "--from", "a.wav"]);
    assert_eq!(text.status.code(), Some(0), "{}", err(&text));
    assert!(
        out(&text).contains("WAV") && out(&text).contains("8000 Hz"),
        "{}",
        out(&text)
    );

    let json_run = run_in(&dir, &["--json", "audio-info", "--from", "a.wav"]);
    assert_eq!(json_run.status.code(), Some(0));
    let doc = document(&json_run);
    assert_eq!(status(&doc), "ok");
    assert_eq!(
        doc.get("command").and_then(Value::as_str),
        Some("audio-info")
    );
    assert_eq!(doc.get("sample_rate"), Some(&Value::Number(8000)));
    assert_eq!(doc.get("exit_code"), Some(&Value::Number(0)));
    assert!(
        err(&json_run).is_empty(),
        "progress stays quiet under --json"
    );

    // A task that could not run: the error goes to standard error in text
    // form, and into the envelope in JSON form; both exit 1.
    let refused = run_in(&dir, &["audio-info", "--from", "missing.wav"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(err(&refused).starts_with("error: "), "{}", err(&refused));
    assert_eq!(out(&refused), "");
    let refused = run_in(&dir, &["--json", "audio-info", "--from", "missing.wav"]);
    assert_eq!(refused.status.code(), Some(1));
    let doc = document(&refused);
    assert_eq!(status(&doc), "error");
    assert!(
        doc.get("stderr")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("cannot read")),
        "{doc:?}"
    );
}

#[test]
fn a_task_that_ran_and_failed_exits_one_with_its_findings() {
    let dir = scratch("failed-build");
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"failing-{}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            std::process::id()
        ),
    )
    .expect("manifest");
    fs::write(
        dir.join("src/main.rs"),
        "fn main() { let x: u32 = \"text\"; }\n",
    )
    .expect("source");

    let text = run_in(&dir, &["compile", "--check"]);
    assert_eq!(text.status.code(), Some(1));
    assert!(out(&text).contains("check failed"), "{}", out(&text));

    let json_run = run_in(&dir, &["--json", "compile", "--check"]);
    assert_eq!(json_run.status.code(), Some(1));
    let doc = document(&json_run);
    assert_eq!(status(&doc), "failed");
    assert_eq!(doc.get("succeeded"), Some(&Value::Bool(false)));
    assert!(
        doc.get("diagnostics")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
        "{doc:?}"
    );
}

#[test]
fn indexed_packs_are_built_inspected_and_verified() {
    let dir = scratch("indexed");
    fs::create_dir_all(dir.join("content/sub")).expect("dirs");
    fs::write(dir.join("content/a.txt"), "alpha ".repeat(40)).expect("a");
    fs::write(dir.join("content/sub/b.bin"), vec![9_u8; 300]).expect("b");

    let built = run_in(
        &dir,
        &[
            "asset-pack",
            "--from",
            "content",
            "--pack",
            "c.pack",
            "--codec",
            "lz4",
        ],
    );
    assert_eq!(built.status.code(), Some(0), "{}", err(&built));
    assert!(
        out(&built).contains("packed 2 entries into c.pack (indexed format, codec lz4)"),
        "{}",
        out(&built)
    );
    let built_json = run_in(
        &dir,
        &[
            "--json",
            "asset-pack",
            "--from",
            "content",
            "--pack",
            "r.pack",
            "--codec",
            "rle",
        ],
    );
    let doc = document(&built_json);
    assert_eq!(doc.get("codec").and_then(Value::as_str), Some("rle"));
    assert_eq!(doc.get("format").and_then(Value::as_str), Some("indexed"));
    assert_eq!(doc.get("entries"), Some(&Value::Number(2)));

    let listing = run_in(&dir, &["asset-inspect", "--pack", "c.pack", "--verify"]);
    assert_eq!(listing.status.code(), Some(0), "{}", err(&listing));
    let text = out(&listing);
    assert!(
        text.contains("a.txt") && text.contains("sub/b.bin"),
        "{text}"
    );
    assert!(text.contains("LZ4B"), "{text}");
    assert!(
        text.contains("2 entries (indexed format), verified"),
        "{text}"
    );
    let plain = run_in(&dir, &["asset-inspect", "--pack", "c.pack"]);
    assert!(
        out(&plain).contains("2 entries (indexed format)\n"),
        "{}",
        out(&plain)
    );
    let stored = run_in(
        &dir,
        &[
            "asset-pack",
            "--from",
            "content",
            "--pack",
            "n.pack",
            "--codec",
            "none",
        ],
    );
    assert_eq!(stored.status.code(), Some(0));
    assert!(out(&run_in(&dir, &["asset-inspect", "--pack", "n.pack"])).contains("stored"));

    let json_listing = run_in(
        &dir,
        &["--json", "asset-inspect", "--pack", "c.pack", "--verify"],
    );
    let doc = document(&json_listing);
    assert_eq!(status(&doc), "ok");
    assert_eq!(doc.get("format").and_then(Value::as_str), Some("indexed"));
    assert_eq!(doc.get("verified"), Some(&Value::Bool(true)));
    let entries = doc
        .get("entries")
        .and_then(Value::as_array)
        .expect("entries");
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].get("codec").and_then(Value::as_str),
        Some("LZ4B")
    );

    // Corrupt a stored payload: listing still works, verification fails.
    let mut bytes = fs::read(dir.join("n.pack")).expect("pack");
    let at = bytes
        .windows(6)
        .position(|window| window == b"alpha ")
        .expect("the stored text");
    bytes[at] = b'X';
    fs::write(dir.join("bad.pack"), &bytes).expect("corrupt");
    let verified = run_in(&dir, &["asset-inspect", "--pack", "bad.pack", "--verify"]);
    assert_eq!(verified.status.code(), Some(1));
    assert!(
        out(&verified).contains("MISMATCH a.txt"),
        "{}",
        out(&verified)
    );
    assert!(
        out(&verified).contains("1 FAILED verification"),
        "{}",
        out(&verified)
    );
    let verified = run_in(
        &dir,
        &["--json", "asset-inspect", "--pack", "bad.pack", "--verify"],
    );
    assert_eq!(verified.status.code(), Some(1));
    let doc = document(&verified);
    assert_eq!(status(&doc), "failed");
    assert_eq!(
        doc.get("mismatched")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(1)
    );
    let unverified = run_in(&dir, &["asset-inspect", "--pack", "bad.pack"]);
    assert_eq!(unverified.status.code(), Some(0));

    // A file that is neither kind of pack is refused by name.
    fs::write(dir.join("junk.pack"), b"not a pack").expect("junk");
    let junk = run_in(&dir, &["asset-inspect", "--pack", "junk.pack"]);
    assert_eq!(junk.status.code(), Some(1));
    // A truncated indexed pack: the magic is there and the table is not.
    fs::write(dir.join("short.pack"), &bytes[..12]).expect("short");
    let short = run_in(&dir, &["asset-inspect", "--pack", "short.pack"]);
    assert_eq!(short.status.code(), Some(1));
    assert!(err(&short).contains("short.pack") || !err(&short).is_empty());
}

#[test]
fn building_a_pack_that_cannot_be_written_says_so() {
    let dir = scratch("pack-failures");
    fs::create_dir_all(dir.join("content")).expect("dirs");
    fs::write(dir.join("content/a.txt"), "x").expect("a");
    fs::create_dir_all(dir.join("occupied")).expect("a directory where a file goes");
    for codec in [None, Some("lz4")] {
        let mut arguments = vec!["asset-pack", "--from", "content", "--pack", "occupied"];
        if let Some(codec) = codec {
            arguments.extend(["--codec", codec]);
        }
        let failed = run_in(&dir, &arguments);
        assert_eq!(failed.status.code(), Some(1), "{codec:?}");
        assert!(
            err(&failed).contains("occupied"),
            "{codec:?}: {}",
            err(&failed)
        );
        arguments.insert(0, "--json");
        let failed = run_in(&dir, &arguments);
        assert_eq!(failed.status.code(), Some(1));
        assert_eq!(status(&document(&failed)), "error");
    }
    let missing = run_in(
        &dir,
        &["asset-pack", "--from", "nowhere", "--pack", "x.pack"],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(err(&missing).contains("nowhere"), "{}", err(&missing));
    let missing = run_in(&dir, &["asset-inspect", "--pack", "nowhere.pack"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        err(&missing).contains("cannot read nowhere.pack"),
        "{}",
        err(&missing)
    );
}

const OBJ: &str = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";

/// A glTF document with one triangle and whatever tables are asked for.
fn gltf_with(tables: &str) -> String {
    format!(
        r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],
"nodes":[{{"mesh":0}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}],
"buffers":[{{"byteLength":36,"uri":"data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA"}}],
"bufferViews":[{{"buffer":0,"byteLength":36}}]{tables}}}"#
    )
}

#[test]
fn a_model_imports_as_a_cooked_scene_with_its_counts() {
    let dir = scratch("import-cooked");
    fs::write(dir.join("tri.obj"), OBJ).expect("obj");
    let text = run_in(
        &dir,
        &[
            "asset-import",
            "--from",
            "tri.obj",
            "--out",
            "tri.model",
            "--cooked",
        ],
    );
    assert_eq!(text.status.code(), Some(0), "{}", err(&text));
    let said = out(&text);
    assert!(said.contains("into tri.model as a cooked model"), "{said}");
    assert!(said.contains("1 meshes, 1 nodes"), "{said}");

    let json_run = run_in(
        &dir,
        &[
            "--json",
            "asset-import",
            "--from",
            "tri.obj",
            "--out",
            "tri2.model",
            "--cooked",
        ],
    );
    let doc = document(&json_run);
    assert_eq!(doc.get("output").and_then(Value::as_str), Some("cooked"));
    let cooked = doc.get("cooked").expect("counts");
    assert_eq!(cooked.get("meshes"), Some(&Value::Number(1)));
    assert!(cooked.get("clips").is_some());
    let info = run_in(&dir, &["asset-info", "--from", "tri2.model"]);
    assert!(out(&info).contains("a cooked model"), "{}", out(&info));

    // A plain import reports its tables in text form.
    fs::write(
        dir.join("scene.gltf"),
        gltf_with(
            r#","materials":[{"pbrMetallicRoughness":{"baseColorFactor":[1,0,0,1]}}],
"images":[{"uri":"data:image/png;base64,AQIDBA=="}]"#,
        ),
    )
    .expect("gltf");
    let plain = run_in(
        &dir,
        &[
            "asset-import",
            "--from",
            "scene.gltf",
            "--out",
            "scene.msh",
            "--images",
            "textures",
        ],
    );
    assert_eq!(plain.status.code(), Some(0), "{}", err(&plain));
    let said = out(&plain);
    assert!(said.contains("1 materials, 1 images"), "{said}");
    assert!(said.contains("wrote textures"), "{said}");
    assert_eq!(
        fs::read(dir.join("textures/image-0.png")).expect("the image"),
        [1, 2, 3, 4]
    );
}

#[test]
fn an_import_that_the_scene_reader_refuses_names_the_refusal() {
    let dir = scratch("import-refused");
    // Readable as geometry, refused as a scene: a node that names a mesh
    // the document does not have.
    fs::write(
        dir.join("bad.gltf"),
        gltf_with("")
            .replace(
                r#""nodes":[{"mesh":0}]"#,
                r#""nodes":[{"mesh":0},{"mesh":9}],"#,
            )
            .replace(
                r#""scenes":[{"nodes":[0]}]"#,
                r#""scenes":[{"nodes":[0,1]}]"#,
            ),
    )
    .expect("gltf");
    let refused = run_in(
        &dir,
        &[
            "--json",
            "asset-import",
            "--from",
            "bad.gltf",
            "--out",
            "o.model",
            "--cooked",
        ],
    );
    assert_eq!(refused.status.code(), Some(1), "{}", out(&refused));
    let doc = document(&refused);
    assert_eq!(status(&doc), "error");
    assert!(
        doc.get("refusal").and_then(Value::as_str).is_some(),
        "{doc:?}"
    );
    assert!(!dir.join("o.model").exists());
}

fn binary_suffix() -> &'static str {
    std::env::consts::EXE_SUFFIX
}

const FAKE_TOOL: &str = r##"
fn main() {
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_stem().unwrap().to_string_lossy().to_string();
    let mode = std::env::var("FAKE_MODE").unwrap_or_default();
    if name == "rustc" {
        if mode == "rustc-fails" {
            println!("rustc partial output");
            eprintln!("rustc is broken");
            std::process::exit(1);
        }
        println!("rustc 1.0.0 (fake)");
        return;
    }
    let first = std::env::args().nth(1).unwrap_or_default();
    if first == "metadata" && mode == "badmetadata" {
        println!("this is not json");
        return;
    }
    match mode.as_str() {
        "diagnostics" => {
            println!("{{bad json");
            println!(r#"{{"reason":"compiler-message","message":{{"spans":[]}}}}"#);
            // Kept: one with no rendering, one whose rendering is long and
            // multi-byte and whose span has no usable line, a note.
            println!(r#"{{"reason":"compiler-message","message":{{"level":"error","message":"bare","spans":[]}}}}"#);
            let long = format!("a{}", "\u{e9}".repeat(3000));
            println!(r#"{{"reason":"compiler-message","message":{{"level":"error","message":"long","rendered":"{long}","spans":[{{"file_name":"src/main.rs","line_start":"x","column_start":1,"is_primary":true}}]}}}}"#);
            println!(r#"{{"reason":"compiler-message","message":{{"level":"note","message":"aside","rendered":"note: aside\n","spans":[]}}}}"#);
            for i in 0..60 {
                println!(r#"{{"reason":"compiler-message","message":{{"level":"error","message":"error {i}","rendered":"error: number {i}\n","spans":[{{"file_name":"src/main.rs","line_start":{i},"column_start":1,"is_primary":true}}]}}}}"#);
            }
            for i in 0..60 {
                println!(r#"{{"reason":"compiler-message","message":{{"level":"warning","message":"warning {i}","rendered":"warning: number {i}\n","spans":[]}}}}"#);
            }
            std::process::exit(101);
        }
        "stderr" => {
            eprintln!("{}", "x".repeat(6000));
            std::process::exit(1);
        }
        "testresults" => {
            println!("test result: ok. ; weird; 1 passed");
            println!("test result: FAILED. 2 passed; 1 failed; 3 ignored; 0 measured");
            println!("test a::b ... FAILED");
            std::process::exit(101);
        }
        "fail" => {
            println!("some output before failing");
            eprintln!("the pinned run broke");
            std::process::exit(3);
        }
        "nojson" => println!("no report here"),
        "badhash" => println!("{{\"digest\":\"12\",\"schedule_hash\":\"0x1\",\"state_hash\":\"0x2\"}}"),
        _ if std::env::args().any(|arg| arg == "renew-sample-gameplay") => {
            println!(r#"{{"rigid":"0x3","character":"0x4","vehicle":"0x5","ai":"0x6","tilemap":"0x7","rigid2d":"0x8"}}"#);
        }
        _ => println!("{{\"digest\":\"0xabc\",\"schedule_hash\":\"0x1\",\"state_hash\":\"0x2\"}}"),
    }
}
"##;

/// A directory holding a fake `cargo` (and, when asked, a fake `rustc`)
/// built once per test process.
fn fake_tools(with_rustc: bool) -> PathBuf {
    fake_tools_of(if with_rustc {
        "with-rustc"
    } else {
        "cargo-only"
    })
}

/// `kind` is `with-rustc`, `cargo-only` or `rustc-only`.
fn fake_tools_of(kind: &'static str) -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    static WITH_RUSTC: OnceLock<PathBuf> = OnceLock::new();
    static CARGO_ONLY: OnceLock<PathBuf> = OnceLock::new();
    static RUSTC_ONLY: OnceLock<PathBuf> = OnceLock::new();
    let base = BUILT.get_or_init(|| {
        let dir = scratch("fake-tools");
        let source = dir.join("fake.rs");
        fs::write(&source, FAKE_TOOL).expect("source");
        let exe = dir.join(format!("fake{}", binary_suffix()));
        let compiled = Command::new("rustc")
            .arg("--edition=2021")
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("rustc runs");
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        dir
    });
    let cell = match kind {
        "with-rustc" => &WITH_RUSTC,
        "cargo-only" => &CARGO_ONLY,
        _ => &RUSTC_ONLY,
    };
    cell.get_or_init(|| {
        let dir = base.join(kind);
        fs::create_dir_all(&dir).expect("tools dir");
        let fake = base.join(format!("fake{}", binary_suffix()));
        if kind != "rustc-only" {
            fs::copy(&fake, dir.join(format!("cargo{}", binary_suffix()))).expect("cargo");
        }
        if kind != "cargo-only" {
            fs::copy(&fake, dir.join(format!("rustc{}", binary_suffix()))).expect("rustc");
        }
        dir
    })
    .clone()
}

fn engine(dir: &Path) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("engine manifest");
}

fn emit(tag: &str, tools: &Path, mode: &str, extra: &[&str]) -> (Output, PathBuf) {
    let dir = scratch(tag);
    engine(&dir);
    let report = dir.join("leg.json");
    let mut arguments = vec!["determinism", "--emit", "leg.json"];
    arguments.extend_from_slice(extra);
    let output = Command::new(env!("CARGO_BIN_EXE_renew"))
        .args(&arguments)
        .current_dir(&dir)
        .env("PATH", tools)
        .env("FAKE_MODE", mode)
        .output()
        .expect("the binary starts");
    (output, report)
}

#[test]
fn an_emitted_leg_records_every_pinned_digest_and_where_it_ran() {
    let (output, report) = emit("emit-ok", &fake_tools(true), "", &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{} {}",
        out(&output),
        err(&output)
    );
    let count = renew_cli::determinism::expected_digest_names().len();
    assert!(
        out(&output).contains(&format!("wrote {count} digests for")),
        "{}",
        out(&output)
    );
    let leg = json::parse(&fs::read_to_string(&report).expect("leg")).expect("JSON");
    assert_eq!(
        leg.get("os").and_then(Value::as_str),
        Some(std::env::consts::OS)
    );
    assert_eq!(
        leg.get("toolchain").and_then(Value::as_str),
        Some("rustc 1.0.0 (fake)")
    );
    let digests = leg
        .get("digests")
        .and_then(Value::as_object)
        .expect("digests");
    assert_eq!(
        digests.len(),
        renew_cli::determinism::expected_digest_names().len()
    );
    for (field, expected) in [
        ("rigid", "0x3"),
        ("character", "0x4"),
        ("vehicle", "0x5"),
        ("ai", "0x6"),
        ("tilemap", "0x7"),
        ("rigid2d", "0x8"),
    ] {
        let key = format!("gameplay/192/{field}");
        let value = digests
            .iter()
            .find(|(name, _)| name == &key)
            .and_then(|(_, value)| value.as_str());
        assert_eq!(value, Some(expected), "{key}");
    }
    assert!(
        digests
            .iter()
            .any(|(name, value)| name == "ui/menu-16/digest" && value.as_str() == Some("0xabc"))
    );

    // A target labels the leg with the platform it names, not the host's.
    let (output, report) = emit(
        "emit-target",
        &fake_tools(true),
        "",
        &["--target", "aarch64-apple-darwin", "--json"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{} {}",
        out(&output),
        err(&output)
    );
    let doc = document(&output);
    assert_eq!(status(&doc), "ok");
    assert!(out(&output).contains("macos/aarch64"), "{}", out(&output));
    let leg = json::parse(&fs::read_to_string(&report).expect("leg")).expect("JSON");
    assert_eq!(leg.get("os").and_then(Value::as_str), Some("macos"));
    assert_eq!(leg.get("arch").and_then(Value::as_str), Some("aarch64"));
}

#[test]
fn an_emit_that_cannot_prove_its_leg_aborts_and_writes_nothing() {
    // A triple the lane cannot label, refused before any build.
    let (output, report) = emit(
        "emit-unknown-triple",
        &fake_tools(true),
        "",
        &["--target", "riscv64gc-unknown-linux-gnu"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("not a target this lane knows how to label"),
        "{}",
        err(&output)
    );
    assert!(!report.exists());

    // A compiler that cannot be read, because it is absent or broken.
    for (tag, tools, mode) in [
        ("emit-no-rustc", fake_tools(false), ""),
        ("emit-bad-rustc", fake_tools(true), "rustc-fails"),
    ] {
        let (output, report) = emit(tag, &tools, mode, &[]);
        assert_eq!(output.status.code(), Some(1), "{tag}");
        assert!(
            err(&output).contains("could not read `rustc --version`"),
            "{tag}: {}",
            err(&output)
        );
        assert!(!report.exists(), "{tag}");
    }

    // A pinned run that fails, one that prints no report, one whose digest
    // is not a digest.
    for (tag, mode, expected) in [
        (
            "emit-run-fails",
            "fail",
            "the pinned run `ui/menu-16` failed",
        ),
        ("emit-no-json", "nojson", "printed no JSON object"),
        (
            "emit-bad-digest",
            "badhash",
            "is not a 0x-prefixed hex string",
        ),
    ] {
        let (output, report) = emit(tag, &fake_tools(true), mode, &["--json"]);
        assert_eq!(output.status.code(), Some(1), "{tag}");
        let combined = format!("{}{}", out(&output), err(&output));
        assert!(combined.contains(expected), "{tag}: {combined}");
        assert!(!report.exists(), "{tag}: a failed leg left a report");
    }
    let (output, _) = emit("emit-run-fails-text", &fake_tools(true), "fail", &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("the pinned run `ui/menu-16` failed"),
        "{}",
        err(&output)
    );

    // An unwritable destination.
    let dir = scratch("emit-unwritable");
    engine(&dir);
    fs::create_dir_all(dir.join("leg.json")).expect("a directory in the way");
    let output = Command::new(env!("CARGO_BIN_EXE_renew"))
        .args(["determinism", "--emit", "leg.json"])
        .current_dir(&dir)
        .env("PATH", fake_tools(true))
        .output()
        .expect("starts");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("could not write `leg.json`"),
        "{}",
        err(&output)
    );
}

#[test]
fn emit_refuses_a_project_and_a_tree_that_is_neither() {
    let project = scratch("emit-project");
    fs::create_dir_all(project.join("src")).expect("src");
    fs::write(
        project.join("src/main.rs"),
        "fn main() {}
",
    )
    .expect("source");
    let manifest = |dependencies: &str| {
        format!(
            "[package]
name = \"just-a-game\"
version = \"0.1.0\"
edition = \"2021\"

             [workspace]

[dependencies]
{dependencies}"
        )
    };
    // A workspace that is not the engine and uses none of its crates.
    fs::write(project.join("Cargo.toml"), manifest("")).expect("manifest");
    let output = run_in(&project, &["determinism", "--emit", "leg.json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("neither is the engine nor depends on a renew crate"),
        "{}",
        err(&output)
    );

    // A game: it depends on an engine crate, and determinism is the
    // engine's own claim.
    fs::create_dir_all(project.join("stub/src")).expect("stub");
    fs::write(project.join("stub/src/lib.rs"), "").expect("stub source");
    fs::write(
        project.join("stub/Cargo.toml"),
        "[package]
name = \"renew-stub\"
version = \"0.1.0\"
edition = \"2021\"
",
    )
    .expect("stub manifest");
    fs::write(
        project.join("Cargo.toml"),
        manifest(
            "renew-stub = { path = \"stub\" }
",
        ),
    )
    .expect("manifest");
    for mode in [["--emit", "leg.json"], ["--compare", "leg.json"]] {
        let mut arguments = vec!["determinism"];
        arguments.extend(mode);
        let output = run_in(&project, &arguments);
        assert_eq!(output.status.code(), Some(1), "{mode:?}");
        assert!(
            err(&output).contains("not available for a project workspace"),
            "{mode:?}: {}",
            err(&output)
        );
    }
}

/// A package directory for the fake cargo to be run in.
fn package_dir(tag: &str) -> PathBuf {
    let dir = scratch(tag);
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").expect("source");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    dir
}

fn with_fake(dir: &Path, tools: &Path, mode: &str, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_renew"))
        .args(arguments)
        .current_dir(dir)
        .env("PATH", tools)
        .env("FAKE_MODE", mode)
        .output()
        .expect("the binary starts")
}

#[test]
fn a_flood_of_diagnostics_is_cut_to_what_a_reader_can_use() {
    let dir = package_dir("flood");
    let output = with_fake(
        &dir,
        &fake_tools(false),
        "diagnostics",
        &["--json", "compile", "--check"],
    );
    assert_eq!(output.status.code(), Some(1), "{}", err(&output));
    let doc = document(&output);
    assert_eq!(doc.get("errors"), Some(&Value::Number(62)));
    assert_eq!(doc.get("warnings"), Some(&Value::Number(60)));
    assert_eq!(doc.get("diagnostics_truncated"), Some(&Value::Bool(true)));
    let kept = doc
        .get("diagnostics")
        .and_then(Value::as_array)
        .expect("diagnostics");
    assert_eq!(kept.len(), 50, "errors first, at most fifty");
    assert!(
        kept.iter()
            .all(|d| d.get("level").and_then(Value::as_str) == Some("error"))
    );
    assert_eq!(
        kept[0].get("message").and_then(Value::as_str),
        Some("bare"),
        "output order is kept"
    );
    assert_eq!(kept[0].get("file"), Some(&Value::Null));
    let long = kept[1]
        .get("rendered")
        .and_then(Value::as_str)
        .expect("rendered");
    assert!(
        long.ends_with("\n\u{2026}") && long.len() <= 4000 + 5,
        "{}",
        long.len()
    );
    assert_eq!(
        kept[1].get("line"),
        Some(&Value::Null),
        "a span whose line is not a number has no line"
    );
    assert_eq!(
        kept[1].get("file").and_then(Value::as_str),
        Some("src/main.rs")
    );

    let text = with_fake(
        &dir,
        &fake_tools(false),
        "diagnostics",
        &["compile", "--check"],
    );
    assert_eq!(text.status.code(), Some(1));
    let said = out(&text);
    assert!(
        said.starts_with("error: bare\n"),
        "no rendering falls back to level and message: {said}"
    );
    assert!(said.contains("(102 more not shown)"), "{said}");
    assert!(
        said.contains("check failed: 62 errors, 60 warnings"),
        "{said}"
    );
}

#[test]
fn a_failure_with_no_compiler_message_shows_the_end_of_cargos_complaint() {
    let dir = package_dir("stderr-tail");
    let output = with_fake(
        &dir,
        &fake_tools(false),
        "stderr",
        &["--json", "compile", "--check"],
    );
    assert_eq!(output.status.code(), Some(1));
    let doc = document(&output);
    let tail = doc
        .get("stderr_tail")
        .and_then(Value::as_str)
        .expect("a tail");
    assert!(
        tail.starts_with('\u{2026}') && tail.len() <= 4000 + 5,
        "{}",
        tail.len()
    );
    assert!(tail.trim_end().ends_with('x'));
}

#[test]
fn test_totals_are_summed_over_every_result_line() {
    let dir = package_dir("test-totals");
    let output = with_fake(
        &dir,
        &fake_tools(false),
        "testresults",
        &["--json", "project-test"],
    );
    assert_eq!(output.status.code(), Some(1));
    let doc = document(&output);
    assert_eq!(doc.get("passed"), Some(&Value::Number(3)));
    assert_eq!(doc.get("failed"), Some(&Value::Number(1)));
    assert_eq!(doc.get("ignored"), Some(&Value::Number(3)));
    assert_eq!(
        doc.get("failures")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(1)
    );
}

#[test]
fn a_cargo_that_cannot_start_is_reported_as_a_task_error() {
    let dir = package_dir("no-cargo");
    let empty = scratch("empty-path");
    let output = with_fake(&dir, &empty, "", &["compile", "--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("cannot start `cargo`"),
        "{}",
        err(&output)
    );
}

#[test]
fn unreadable_sample_metadata_is_reported() {
    let dir = scratch("bad-metadata");
    engine(&dir);
    let output = with_fake(
        &dir,
        &fake_tools(false),
        "badmetadata",
        &["headless", "demo"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(err(&output).contains("cargo metadata:"), "{}", err(&output));
}

#[test]
fn a_pinned_run_that_cannot_start_aborts_the_emit() {
    let (output, report) = emit("emit-no-cargo", &fake_tools_of("rustc-only"), "", &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        err(&output).contains("could not start `ui/menu-16`"),
        "{}",
        err(&output)
    );
    assert!(!report.exists());
}

#[test]
fn a_leg_whose_digests_are_not_a_table_is_refused_by_the_comparison() {
    let dir = scratch("compare-bad-leg");
    engine(&dir);
    for name in ["a.json", "b.json"] {
        fs::write(
            dir.join(name),
            r#"{"schema_version":1,"os":"linux","arch":"x86_64","toolchain":"rustc 1.0.0","digests":[1,2]}"#,
        )
        .expect("leg");
    }
    let output = run_in(
        &dir,
        &["determinism", "--compare", "a.json", "--compare", "b.json"],
    );
    assert_eq!(output.status.code(), Some(1));
    let said = format!("{}{}", out(&output), err(&output));
    assert!(said.contains("`digests` is not an object"), "{said}");
}

#[test]
fn a_model_whose_images_sit_beside_it_imports_cooked() {
    let dir = scratch("import-external");
    fs::write(dir.join("tex.png"), [1_u8, 2, 3, 4]).expect("image file");
    fs::write(
        dir.join("scene.gltf"),
        gltf_with(r#","images":[{"uri":"tex.png"}]"#),
    )
    .expect("gltf");
    let output = run_in(
        &dir,
        &[
            "--json",
            "asset-import",
            "--from",
            "scene.gltf",
            "--out",
            "o.model",
            "--cooked",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", out(&output));
    let doc = document(&output);
    assert_eq!(
        doc.get("cooked").and_then(|c| c.get("images")),
        Some(&Value::Number(1)),
        "the image was found beside the model: {doc:?}"
    );
}

#[test]
fn cooked_imports_are_refused_for_what_the_scene_reader_cannot_resolve() {
    let dir = scratch("import-scene-refusals");
    for (name, tables) in [
        ("skin.gltf", r#","skins":[{"joints":[7]}]"#),
        (
            "animation.gltf",
            r#","animations":[{"channels":[{"sampler":3,"target":{"node":0,"path":"translation"}}],"samplers":[]}]"#,
        ),
    ] {
        fs::write(dir.join(name), gltf_with(tables)).expect("gltf");
        // As a mesh it reads; as a scene it is refused, and the refusal's
        // name rides along for a program to read.
        let plain = run_in(
            &dir,
            &["asset-import", "--from", name, "--out", "plain.msh"],
        );
        assert_eq!(plain.status.code(), Some(0), "{name}: {}", err(&plain));
        let cooked = run_in(
            &dir,
            &[
                "--json",
                "asset-import",
                "--from",
                name,
                "--out",
                "o.model",
                "--cooked",
            ],
        );
        assert_eq!(cooked.status.code(), Some(1), "{name}");
        let doc = document(&cooked);
        assert_eq!(status(&doc), "error", "{name}");
        assert!(
            doc.get("refusal").and_then(Value::as_str).is_some(),
            "{name}: {doc:?}"
        );
        assert!(!dir.join("o.model").exists(), "{name}");
    }
    // A material naming a texture that is not there: the mesh imports and
    // says what it could not read.
    fs::write(
        dir.join("tex.gltf"),
        gltf_with(
            r#","textures":[],"materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":5}}}]"#,
        ),
    )
    .expect("gltf");
    let output = run_in(
        &dir,
        &["asset-import", "--from", "tex.gltf", "--out", "o.msh"],
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(
        out(&output).contains("its materials and images were not read"),
        "{}",
        out(&output)
    );
}

#[cfg(unix)]
mod unix_only {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn permissions_bind(dir: &Path) -> bool {
        let probe = dir.join("probe-dir");
        fs::create_dir_all(&probe).expect("probe");
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o000)).expect("chmod");
        let binds = fs::read_dir(&probe).is_err();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).expect("chmod");
        binds
    }

    #[test]
    fn a_working_directory_that_is_gone_stops_every_task() {
        let dir = scratch("gone-cwd");
        let doomed = dir.join("doomed");
        fs::create_dir_all(&doomed).expect("dir");
        for (arguments, expected) in [
            (
                "audio-info --from x.wav",
                "cannot read the working directory",
            ),
            ("check", "the working directory could not be read"),
        ] {
            let output = Command::new("sh")
                .arg("-c")
                .arg(format!(
                    "mkdir -p '{d}' && cd '{d}' && rmdir '{d}' && exec '{bin}' {arguments}",
                    d = doomed.display(),
                    bin = env!("CARGO_BIN_EXE_renew"),
                ))
                .output()
                .expect("runs");
            assert!(!output.status.success(), "{arguments}");
            assert!(
                err(&output).contains(expected),
                "{arguments}: {}",
                err(&output)
            );
        }
    }

    #[test]
    fn a_pack_of_unreadable_content_names_what_it_could_not_read() {
        let dir = scratch("unreadable-content");
        if !permissions_bind(&dir) {
            return;
        }
        fs::create_dir_all(dir.join("tree/closed")).expect("dirs");
        fs::write(dir.join("tree/secret.txt"), "x").expect("file");
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o000))
            .expect("chmod");
        let listing = run_in(&dir, &["asset-pack", "--from", "tree", "--pack", "p.pack"]);
        fs::set_permissions(dir.join("tree/closed"), fs::Permissions::from_mode(0o755))
            .expect("chmod");
        assert_eq!(listing.status.code(), Some(1));
        assert!(
            err(&listing).contains("cannot read") && err(&listing).contains("closed"),
            "{}",
            err(&listing)
        );

        fs::set_permissions(
            dir.join("tree/secret.txt"),
            fs::Permissions::from_mode(0o000),
        )
        .expect("chmod");
        let reading = run_in(&dir, &["asset-pack", "--from", "tree", "--pack", "p.pack"]);
        fs::set_permissions(
            dir.join("tree/secret.txt"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        assert_eq!(reading.status.code(), Some(1));
        assert!(
            err(&reading).contains("cannot read") && err(&reading).contains("secret.txt"),
            "{}",
            err(&reading)
        );
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "macOS caps a whole path at 1024 bytes, so no file there carries a name longer than a pack allows"
    )]
    fn a_name_longer_than_a_pack_allows_is_refused() {
        let dir = scratch("long-name-pack");
        let mut deep = dir.join("tree");
        for _ in 0..5 {
            deep = deep.join("d".repeat(250));
        }
        fs::create_dir_all(&deep).expect("deep dirs");
        fs::write(deep.join("file.bin"), b"x").expect("file");
        let output = run_in(&dir, &["asset-pack", "--from", "tree", "--pack", "p.pack"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(err(&output).contains("file.bin"), "{}", err(&output));
    }
}

#[test]
fn the_module_table_lists_what_a_release_promises_first() {
    let dir = scratch("modules");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/s\", \"crates/b\"]\nresolver = \"2\"\n\n\
         [workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace");
    for (name, maturity) in [("b", "bootstrap"), ("s", "stable")] {
        let root = dir.join("crates").join(name);
        fs::create_dir_all(root.join("src")).expect("dirs");
        fs::write(root.join("src/lib.rs"), "").expect("lib");
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[package]\nname = \"renew-{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [package.metadata.renew]\npurpose = \"p\"\nmaturity = \"{maturity}\"\ncore = false\n\
                 extension_points = []\nsimulation = false\n"
            ),
        )
        .expect("manifest");
    }
    let output = run_in(&dir, &["modules"]);
    assert_eq!(output.status.code(), Some(0), "{}", err(&output));
    let said = out(&output);
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].starts_with("renew-s") && lines[0].contains("stable"),
        "{said}"
    );
    assert!(
        lines[1].starts_with("renew-b") && lines[1].contains("bootstrap"),
        "{said}"
    );
    assert!(said.ends_with("2 module(s), 1 stable\n"), "{said}");
}
