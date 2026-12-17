//! The server driven in process: `serve` reads JSON-RPC lines from a
//! pipe the test controls and writes responses to a buffer the test reads,
//! so every protocol rule, tool and limit can be checked quickly.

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

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use renew_json::tree::Tree;
use renew_mcp::{Config, serve};

/// A reader fed by the test, one chunk at a time; it ends when the sender
/// is dropped.
struct Pipe {
    chunks: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    at: usize,
}

impl Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for Pipe {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.at >= self.pending.len() {
            match self.chunks.recv() {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.at = 0;
                }
                Err(_) => return Ok(&[]),
            }
        }
        Ok(&self.pending[self.at..])
    }

    fn consume(&mut self, amount: usize) {
        self.at += amount;
    }
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A running server and the means to talk to it.
struct Client {
    send: Option<Sender<Vec<u8>>>,
    sink: Sink,
    server: Option<JoinHandle<std::io::Result<()>>>,
    next: u64,
}

const MODERN: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

impl Client {
    fn start(config: Config) -> Self {
        let (send, receive) = channel();
        let sink = Sink::default();
        let writer = sink.clone();
        let server = std::thread::spawn(move || {
            serve(
                Pipe {
                    chunks: receive,
                    pending: Vec::new(),
                    at: 0,
                },
                writer,
                config,
            )
        });
        Self {
            send: Some(send),
            sink,
            server: Some(server),
            next: 1,
        }
    }

    fn line(&self, text: &str) {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\n');
        self.send
            .as_ref()
            .expect("input open")
            .send(bytes)
            .expect("the server is listening");
    }

    fn messages(&self) -> Vec<Tree> {
        let bytes = self.sink.0.lock().expect("sink").clone();
        String::from_utf8(bytes)
            .expect("utf-8 output")
            .lines()
            .map(|line| Tree::parse(line.as_bytes()).expect("every output line is JSON"))
            .collect()
    }

    /// The response to request `id`, waiting for it.
    fn response(&self, id: u64) -> Tree {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some(found) = self
                .messages()
                .into_iter()
                .find(|message| message.get("id").and_then(Tree::as_u64) == Some(id))
            {
                return found;
            }
            assert!(Instant::now() < deadline, "no response to request {id}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Send a request with modern metadata (or none, with `meta == false`).
    fn ask(&mut self, method: &str, params: &str, meta: bool) -> Tree {
        let id = self.next;
        self.next += 1;
        let params = if meta && params == "{}" {
            format!("{{{MODERN}}}")
        } else if meta && !params.contains("_meta") {
            let inner = params.strip_suffix('}').expect("an object");
            format!("{inner},{MODERN}}}")
        } else {
            params.to_string()
        };
        self.line(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        ));
        self.response(id)
    }

    fn modern(&mut self, method: &str, params: &str) -> Tree {
        self.ask(method, params, true)
    }

    fn plain(&mut self, method: &str, params: &str) -> Tree {
        self.ask(method, params, false)
    }

    fn call(&mut self, tool: &str, arguments: &str) -> Tree {
        let result = self.modern(
            "tools/call",
            &format!(r#"{{"name":"{tool}","arguments":{arguments}}}"#),
        );
        result.get("result").cloned().unwrap_or(result)
    }

    /// Close the input and wait for the server to stop.
    fn finish(mut self) -> Vec<Tree> {
        drop(self.send.take());
        self.server
            .take()
            .expect("running")
            .join()
            .expect("no panic")
            .expect("a clean end");
        self.messages()
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("serve-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn config(root: &Path) -> Config {
    let mut config = Config::new(root.to_path_buf());
    config.timeout = Duration::from_secs(300);
    config
}

fn code(message: &Tree) -> Option<i64> {
    message
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Tree::as_i64)
}

fn error_text(message: &Tree) -> String {
    message
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Tree::as_str)
        .unwrap_or_default()
        .to_string()
}

fn structured<'a>(result: &'a Tree, key: &str) -> Option<&'a Tree> {
    result
        .get("structuredContent")
        .and_then(|content| content.get(key))
}

fn is_error(result: &Tree) -> bool {
    matches!(result.get("isError"), Some(Tree::Bool(true)))
}

fn first_text(result: &Tree) -> String {
    result
        .get("content")
        .map(|content| content.elements().to_vec())
        .unwrap_or_default()
        .iter()
        .find_map(|item| item.get("text").and_then(Tree::as_str).map(str::to_string))
        .unwrap_or_default()
}

/// A workspace the tool takes for an engine checkout, with two crates.
fn engine(dir: &Path) {
    fs::create_dir_all(dir).expect("engine dir");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    for (name, body, readme) in [
        (
            "alpha",
            "/// Adds the widgets together.\npub fn add_widgets() {\n}\n".to_string(),
            "# renew-alpha\n\nWidgets wobble predictably.\n",
        ),
        (
            "wide",
            {
                let mut text = String::new();
                for index in 0..1500 {
                    writeln!(
                        text,
                        "pub fn a_function_with_a_very_long_name_{index:0>60}() {{
}}"
                    )
                    .expect("a string takes text");
                }
                text
            },
            "# renew-wide\n",
        ),
    ] {
        let root = dir.join("crates").join(name);
        fs::create_dir_all(root.join("src")).expect("crate dirs");
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[package]\nname = \"renew-{name}\"\ndescription = \"The {name} crate.\"\n\n\
                 [package.metadata.renew]\npurpose = \"Purpose of {name}.\"\nmaturity = \"bootstrap\"\n"
            ),
        )
        .expect("manifest");
        fs::write(root.join("src/lib.rs"), body).expect("lib");
        fs::write(root.join("README.md"), readme).expect("readme");
    }
}

const GAME: &str = r#"
use std::fs;
const PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0xd, 0xa, 0x1a, 0xa, 0x0, 0x0, 0x0, 0xd, 0x49, 0x48, 0x44, 0x52, 0x0,
    0x0, 0x0, 0x1, 0x0, 0x0, 0x0, 0x1, 0x8, 0x6, 0x0, 0x0, 0x0, 0x1f, 0x15, 0xc4, 0x89, 0x0, 0x0,
    0x0, 0xd, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x0, 0x5,
    0x0, 0x1, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x0, 0x0, 0x0, 0x0, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let value = |flag: &str| {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
    };
    let mode = fs::read_to_string("mode.txt").unwrap_or_default();
    let mode = mode.trim().to_string();
    if mode == "sleep" {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    let ticks: u64 = value("--ticks").and_then(|t| t.parse().ok()).unwrap_or(1);
    let seed: u64 = value("--seed").and_then(|t| t.parse().ok()).unwrap_or(7);
    let mut digest = ticks * 1000 + seed;
    if mode == "differ" {
        let n: u64 = fs::read_to_string("count.txt").ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        fs::write("count.txt", (n + 1).to_string()).unwrap();
        digest += n;
    }
    if let Some(path) = value("--shot") {
        let mut bytes = PNG.to_vec();
        if mode == "bigshot" {
            bytes.extend(std::iter::repeat(0u8).take(9 << 20));
        }
        fs::write(&path, bytes).unwrap();
    }
    let kind = if value("--shot").is_some() { "shot" } else { "headless" };
    println!(
        "{{\"mode\":\"{kind}\",\"ticks\":{ticks},\"frames\":{ticks},\"seed\":{seed},\"digest\":\"{digest:016x}\",\"wall_nanos\":5000000,\"shots\":[]}}"
    );
}
"#;

const PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0xd, 0xa, 0x1a, 0xa, 0x0, 0x0, 0x0, 0xd, 0x49, 0x48, 0x44, 0x52, 0x0,
    0x0, 0x0, 0x1, 0x0, 0x0, 0x0, 0x1, 0x8, 0x6, 0x0, 0x0, 0x0, 0x1f, 0x15, 0xc4, 0x89, 0x0, 0x0,
    0x0, 0xd, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x0, 0x5,
    0x0, 0x1, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x0, 0x0, 0x0, 0x0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42,
    0x60, 0x82,
];

/// A buildable project under `root/name` whose binary is the fake game.
/// The package name is unique per directory because cargo derives artifact
/// names from it and the build directory is shared.
fn game(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("src")).expect("src");
    let unique = format!(
        "{name}-{}",
        root.file_name()
            .map_or_else(String::new, |leaf| leaf.to_string_lossy().into_owned())
    );
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{unique}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[features]\nextra = []\n"
        ),
    )
    .expect("manifest");
    fs::write(dir.join("src/main.rs"), GAME).expect("source");
    dir
}

#[test]
fn the_current_revision_needs_no_handshake() {
    let root = scratch("modern");
    engine(&root.join("engine"));
    let mut cfg = config(&root);
    cfg.engine = Some(root.join("engine"));
    let mut client = Client::start(cfg);

    let discover = client.modern("server/discover", "{}");
    let result = discover.get("result").expect("a result");
    assert_eq!(
        result.get("resultType").and_then(Tree::as_str),
        Some("complete")
    );
    assert_eq!(result.get("ttlMs").and_then(Tree::as_u64), Some(60_000));
    assert_eq!(
        result.get("cacheScope").and_then(Tree::as_str),
        Some("private")
    );
    assert!(
        result
            .get("instructions")
            .and_then(Tree::as_str)
            .is_some_and(|text| text.contains(root.to_string_lossy().as_ref()))
    );
    assert_eq!(
        result
            .get("_meta")
            .and_then(|meta| meta.get("io.modelcontextprotocol/serverInfo"))
            .and_then(|info| info.get("name"))
            .and_then(Tree::as_str),
        Some("renew-mcp")
    );

    // A ping with metadata gets a decorated empty result; without it the
    // bare handshake-era answer.
    let ping = client.modern("ping", "{}");
    assert_eq!(
        ping.get("result")
            .and_then(|r| r.get("resultType"))
            .and_then(Tree::as_str),
        Some("complete")
    );
    let bare = client.plain("ping", "{}");
    assert_eq!(bare.get("result"), Some(&Tree::object()));

    // Logging level can be set per request; tools list carries its caching hint.
    let listed = client.modern(
        "tools/list",
        r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/logLevel":"debug"}}"#,
    );
    let tools = listed
        .get("result")
        .and_then(|r| r.get("tools"))
        .expect("tools")
        .elements()
        .to_vec();
    assert_eq!(tools.len(), 19);
    assert_eq!(
        listed
            .get("result")
            .and_then(|r| r.get("ttlMs"))
            .and_then(Tree::as_u64),
        Some(300_000)
    );
    let engine_info = tools
        .iter()
        .find(|tool| tool.get("name").and_then(Tree::as_str) == Some("engine_info"))
        .expect("engine_info");
    assert_eq!(
        engine_info
            .get("annotations")
            .and_then(|a| a.get("readOnlyHint")),
        Some(&Tree::Bool(true))
    );
    let create = tools
        .iter()
        .find(|tool| tool.get("name").and_then(Tree::as_str) == Some("create_project"))
        .expect("create_project");
    assert_eq!(
        create
            .get("inputSchema")
            .and_then(|s| s.get("required"))
            .map(|r| r.elements().len()),
        Some(1)
    );

    // Logging levels are only settable after a handshake.
    let level = client.modern("logging/setLevel", r#"{"level":"info"}"#);
    assert_eq!(code(&level), Some(-32601), "{level:?}");
    let unknown = client.modern("tools/unknown", "{}");
    assert_eq!(code(&unknown), Some(-32601));
    assert!(error_text(&unknown).contains("tools/unknown"));
    let messages = client.finish();
    assert!(
        messages
            .iter()
            .all(|m| m.get("jsonrpc").and_then(Tree::as_str) == Some("2.0"))
    );
}

#[test]
fn a_request_must_name_a_usable_revision() {
    let root = scratch("revisions");
    let mut client = Client::start(config(&root));

    let none = client.plain("tools/list", "{}");
    assert_eq!(code(&none), Some(-32602));
    assert!(
        error_text(&none).contains("no protocol version"),
        "{none:?}"
    );

    let wrong = client.plain(
        "tools/list",
        r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"1999-01-01","io.modelcontextprotocol/clientCapabilities":{}}}"#,
    );
    assert_eq!(code(&wrong), Some(-32022));
    let data = wrong
        .get("error")
        .and_then(|e| e.get("data"))
        .expect("data");
    assert_eq!(
        data.get("requested").and_then(Tree::as_str),
        Some("1999-01-01")
    );
    assert_eq!(data.get("supported").map(|s| s.elements().len()), Some(1));

    let not_text = client.plain(
        "tools/list",
        r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":7}}"#,
    );
    assert_eq!(code(&not_text), Some(-32602));
    assert!(error_text(&not_text).contains("must be a string"));

    let no_capabilities = client.plain(
        "tools/list",
        r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}"#,
    );
    assert_eq!(code(&no_capabilities), Some(-32602));
    assert!(error_text(&no_capabilities).contains("clientCapabilities"));

    for (level, expected) in [
        ("\"loud\"", "unknown log level `loud`"),
        ("3", "the log level must be a string"),
    ] {
        let bad = client.plain(
            "tools/list",
            &format!(
                r#"{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"io.modelcontextprotocol/logLevel":{level}}}}}"#
            ),
        );
        assert_eq!(code(&bad), Some(-32602));
        assert!(error_text(&bad).contains(expected), "{bad:?}");
    }
    client.finish();
}

#[test]
fn malformed_messages_are_answered_and_the_server_goes_on() {
    let root = scratch("malformed");
    let mut client = Client::start(config(&root));

    client.line("{not json");
    client.line("[1,2]");
    client.line(r#"{"id":5,"method":"ping"}"#);
    client.line(r#"{"jsonrpc":"2.0","id":6}"#);
    client.line(r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping","params":{}}"#);
    client.line(r#"{"jsonrpc":"2.0","id":8,"method":"ping","params":[1]}"#);
    // Noise the server never asked for, and notifications, get no reply.
    client.line(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
    client.line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    client
        .line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#);
    client.line("   ");
    // A line over the limit is skipped whole.
    let mut long = vec![b'x'; (8 << 20) + 16];
    long.push(b'\n');
    client
        .send
        .as_ref()
        .expect("open")
        .send(long)
        .expect("sent");
    let last = client.modern("ping", "{}");
    assert!(last.get("result").is_some());

    let messages = client.finish();
    let errors: Vec<(i64, String)> = messages
        .iter()
        .filter(|m| m.get("error").is_some())
        .map(|m| (code(m).unwrap_or(0), error_text(m)))
        .collect();
    assert_eq!(errors.len(), 7, "{errors:?}");
    assert_eq!(errors[0].0, -32700);
    assert!(errors[0].1.contains("not JSON"));
    assert_eq!(errors[1].0, -32600);
    assert!(errors[1].1.contains("batches"));
    assert_eq!(errors[2].0, -32600);
    assert!(errors[2].1.contains("jsonrpc"));
    assert_eq!(errors[3].0, -32600);
    assert!(errors[3].1.contains("string `method`"));
    assert_eq!(errors[4].0, -32600);
    assert!(errors[4].1.contains("`id` must be"));
    assert_eq!(errors[5].0, -32602);
    assert!(errors[5].1.contains("`params` must be an object"));
    assert_eq!(errors[6].0, -32700);
    assert!(errors[6].1.contains("8 MiB"));
    // The malformed requests' own ids are echoed where they were usable.
    let with_ids: Vec<Option<u64>> = messages
        .iter()
        .filter(|m| m.get("error").is_some())
        .map(|m| m.get("id").and_then(Tree::as_u64))
        .collect();
    assert_eq!(with_ids[2], Some(5));
    assert_eq!(with_ids[3], Some(6));
    assert_eq!(with_ids[5], Some(8));
}

#[test]
fn the_handshake_revisions_are_answered_after_initialize() {
    let root = scratch("legacy");
    let mut client = Client::start(config(&root));

    let missing = client.plain("initialize", "{}");
    assert_eq!(code(&missing), Some(-32602));
    let init = client.plain(
        "initialize",
        r#"{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}"#,
    );
    let result = init.get("result").expect("result");
    assert_eq!(
        result.get("protocolVersion").and_then(Tree::as_str),
        Some("2025-03-26")
    );
    assert!(
        result.get("resultType").is_none(),
        "no per-request decoration"
    );
    assert_eq!(
        result
            .get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(Tree::as_str),
        Some("renew-mcp")
    );
    // A revision it does not know is answered with the newest it does.
    let again = client.plain("initialize", r#"{"protocolVersion":"2031-01-01"}"#);
    assert_eq!(
        again
            .get("result")
            .and_then(|r| r.get("protocolVersion"))
            .and_then(Tree::as_str),
        Some("2025-11-25")
    );

    // After the handshake, requests carry no metadata.
    let list = client.plain("tools/list", "{}");
    assert!(list.get("result").and_then(|r| r.get("ttlMs")).is_none());
    assert_eq!(
        list.get("result")
            .and_then(|r| r.get("tools"))
            .map(|t| t.elements().len()),
        Some(19)
    );
    let ping = client.plain("ping", "{}");
    assert_eq!(ping.get("result"), Some(&Tree::object()));

    let level = client.plain("logging/setLevel", r#"{"level":"warning"}"#);
    assert_eq!(level.get("result"), Some(&Tree::object()));
    let bad = client.plain("logging/setLevel", r#"{"level":"shouting"}"#);
    assert_eq!(code(&bad), Some(-32602));

    // A missing resource is reported with this era's own code.
    let gone = client.plain("resources/read", r#"{"uri":"renew://nothing"}"#);
    assert_eq!(code(&gone), Some(-32002));
    assert_eq!(
        gone.get("error")
            .and_then(|e| e.get("data"))
            .and_then(|d| d.get("uri"))
            .and_then(Tree::as_str),
        Some("renew://nothing")
    );
    client.finish();
}

#[test]
fn resources_and_prompts_are_listed_and_read() {
    let root = scratch("catalog");
    engine(&root.join("engine"));
    let mut cfg = config(&root);
    cfg.engine = Some(root.join("engine"));
    let mut client = Client::start(cfg);

    let listed = client.modern("resources/list", "{}");
    let resources = listed
        .get("result")
        .and_then(|r| r.get("resources"))
        .expect("resources")
        .elements()
        .to_vec();
    let uris: Vec<&str> = resources
        .iter()
        .filter_map(|r| r.get("uri").and_then(Tree::as_str))
        .collect();
    for wanted in [
        "renew://guide/getting-started",
        "renew://template/3d/src/main.rs",
        "renew://template/headless/AGENTS.md",
        "renew://crate/alpha/readme",
        "renew://crate/alpha/api",
    ] {
        assert!(uris.contains(&wanted), "{wanted} missing from {uris:?}");
    }
    let mime = |uri: &str| {
        resources
            .iter()
            .find(|r| r.get("uri").and_then(Tree::as_str) == Some(uri))
            .and_then(|r| r.get("mimeType").and_then(Tree::as_str))
            .map(str::to_string)
    };
    assert_eq!(
        mime("renew://template/3d/src/main.rs").as_deref(),
        Some("text/x-rust")
    );
    assert_eq!(
        mime("renew://template/3d/Cargo.toml").as_deref(),
        Some("text/plain")
    );
    assert_eq!(
        mime("renew://guide/getting-started").as_deref(),
        Some("text/markdown")
    );

    let templates = client.modern("resources/templates/list", "{}");
    assert_eq!(
        templates
            .get("result")
            .and_then(|r| r.get("resourceTemplates"))
            .map(|t| t.elements().len()),
        Some(2)
    );

    let read = |client: &mut Client, uri: &str| {
        client.modern("resources/read", &format!(r#"{{"uri":"{uri}"}}"#))
    };
    let contents = |response: &Tree| -> String {
        response
            .get("result")
            .and_then(|r| r.get("contents"))
            .and_then(|c| c.elements().first().cloned())
            .and_then(|c| c.get("text").and_then(Tree::as_str).map(str::to_string))
            .unwrap_or_else(|| panic!("no contents in {response:?}"))
    };
    assert!(contents(&read(&mut client, "renew://guide/getting-started")).contains("renew"));
    assert!(contents(&read(&mut client, "renew://template/2d/src/main.rs")).contains("fn main"));
    let agents = contents(&read(&mut client, "renew://template/ui/AGENTS.md"));
    assert!(!agents.contains("{{template_notes}}"), "{agents}");
    assert!(contents(&read(&mut client, "renew://crate/alpha/readme")).contains("Widgets wobble"));
    assert!(contents(&read(&mut client, "renew://crate/renew-alpha/api")).contains("add_widgets"));
    for missing in [
        "renew://crate/alpha/other",
        "renew://crate/nosuch/readme",
        "renew://template/9d/x",
        "renew://template/3d/nosuch.rs",
        "renew://elsewhere",
        "renew://template/3d",
    ] {
        let response = read(&mut client, missing);
        assert_eq!(code(&response), Some(-32602), "{missing}: {response:?}");
        assert!(error_text(&response).contains("Resource not found"));
    }
    let no_uri = client.modern("resources/read", "{}");
    assert_eq!(code(&no_uri), Some(-32602));

    let prompts = client.modern("prompts/list", "{}");
    let names: Vec<&str> = prompts
        .get("result")
        .and_then(|r| r.get("prompts"))
        .expect("prompts")
        .elements()
        .iter()
        .filter_map(|p| p.get("name").and_then(Tree::as_str))
        .collect::<Vec<_>>();
    assert_eq!(names, ["start_3d_game", "add_physics", "add_hud"]);

    let prompt_text = |client: &mut Client, name: &str, arguments: &str| -> Tree {
        client.modern(
            "prompts/get",
            &format!(r#"{{"name":"{name}","arguments":{arguments}}}"#),
        )
    };
    let start = prompt_text(
        &mut client,
        "start_3d_game",
        r#"{"name":"lander","idea":"land softly"}"#,
    );
    let body = first_message(&start);
    assert!(
        body.contains("`lander`") && body.contains("The game: land softly."),
        "{body}"
    );
    let physics = first_message(&prompt_text(
        &mut client,
        "add_physics",
        r#"{"dimensions":"2d","objects":"crates"}"#,
    ));
    assert!(
        physics.contains("renew-physics2d") && physics.contains("The objects: crates."),
        "{physics}"
    );
    let physics3 = first_message(&prompt_text(&mut client, "add_physics", "{}"));
    assert!(physics3.contains("renew-rigid"), "{physics3}");
    let hud = first_message(&prompt_text(&mut client, "add_hud", r#"{"content":"   "}"#));
    assert!(
        hud.contains("a score and a health bar"),
        "blank arguments are not given: {hud}"
    );
    let hud = first_message(&prompt_text(
        &mut client,
        "add_hud",
        r#"{"content":"a compass"}"#,
    ));
    assert!(hud.contains("showing a compass"), "{hud}");

    let missing = prompt_text(&mut client, "start_3d_game", "{}");
    assert_eq!(code(&missing), Some(-32602));
    assert!(error_text(&missing).contains("needs name"), "{missing:?}");
    let unknown = prompt_text(&mut client, "nonesuch", "{}");
    assert!(error_text(&unknown).contains("no prompt `nonesuch`"));
    let nameless = client.modern("prompts/get", "{}");
    assert_eq!(code(&nameless), Some(-32602));
    client.finish();
}

fn first_message(response: &Tree) -> String {
    response
        .get("result")
        .and_then(|r| r.get("messages"))
        .and_then(|m| m.elements().first().cloned())
        .and_then(|m| {
            m.get("content")
                .and_then(|c| c.get("text"))
                .and_then(Tree::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("no message in {response:?}"))
}

#[test]
fn the_documentation_tools_read_the_engine() {
    let root = scratch("docs");
    engine(&root.join("engine"));
    let mut cfg = config(&root);
    cfg.engine = Some(root.join("engine"));
    let mut client = Client::start(cfg);

    let info = client.call("engine_info", "{}");
    assert!(!is_error(&info));
    assert_eq!(
        structured(&info, "engine_version").and_then(Tree::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(structured(&info, "crates").and_then(Tree::as_u64), Some(2));
    assert_eq!(
        structured(&info, "root_has_project"),
        Some(&Tree::Bool(false))
    );
    assert_eq!(structured(&info, "offline_builds"), Some(&Tree::Bool(true)));
    assert_eq!(
        structured(&info, "timeout_secs").and_then(Tree::as_u64),
        Some(300)
    );
    assert_eq!(
        structured(&info, "protocol_versions").map(|v| v.elements().len()),
        Some(5)
    );
    assert!(
        first_text(&info).contains("2 engine crates documented"),
        "{}",
        first_text(&info)
    );

    let crates = client.call("list_crates", "{}");
    assert_eq!(structured(&crates, "count").and_then(Tree::as_u64), Some(2));
    let search = client.call("search_docs", r#"{"query":"widgets wobble"}"#);
    assert_eq!(
        structured(&search, "hits").map(|h| h.elements().len()),
        Some(1)
    );
    let api = client.call("crate_api", r#"{"crate":"alpha"}"#);
    assert!(
        structured(&api, "api")
            .and_then(Tree::as_str)
            .is_some_and(|api| api.contains("add_widgets")),
        "{api:?}"
    );
    let missing = client.call("crate_api", r#"{"crate":"zzz"}"#);
    assert!(is_error(&missing));
    assert!(first_text(&missing).contains("no engine crate `zzz`"));
    let templates = client.call("list_templates", "{}");
    assert_eq!(
        structured(&templates, "templates").map(|t| t.elements().len()),
        Some(4)
    );

    // A summary larger than a result may hold is cut, with its length said;
    // the structured copy that would repeat it is left out.
    let wide = client.call("crate_api", r#"{"crate":"wide"}"#);
    let text = first_text(&wide);
    assert!(
        text.contains("more bytes)"),
        "{}",
        &text[text.len().saturating_sub(100)..]
    );
    assert!(text.len() < 100_100, "{}", text.len());
    assert_eq!(wide.get("content").map(|c| c.elements().len()), Some(1));
    assert!(structured(&wide, "api").is_some());
    client.finish();
}

#[test]
fn arguments_are_checked_and_paths_confined() {
    let root = scratch("arguments");
    let mut client = Client::start(config(&root));
    for (tool, arguments, expected) in [
        ("search_docs", "{}", "search_docs needs `query`"),
        ("search_docs", r#"{"query":1}"#, "`query` must be a string"),
        (
            "search_docs",
            r#"{"query":"x","extra":true}"#,
            "`extra` is not an argument",
        ),
        (
            "run_headless",
            r#"{"ticks":0}"#,
            "an integer from 1 to 1000000",
        ),
        (
            "run_headless",
            r#"{"ticks":2.5}"#,
            "an integer from 1 to 1000000",
        ),
        (
            "run_headless",
            r#"{"features":"x"}"#,
            "an array of at most 32 strings",
        ),
        (
            "bake_font",
            r#"{"from":"f","out":"o","size":1}"#,
            "a number from 4 to 512",
        ),
        (
            "create_project",
            r#"{"name":"x","template":"4d"}"#,
            "one of 3d, 2d, ui, headless",
        ),
        ("build_project", r#"{"release":"yes"}"#, "true or false"),
        (
            "inspect_asset",
            r#"{"path":"../outside.txt"}"#,
            "`..` segments are not allowed",
        ),
        (
            "inspect_asset",
            r#"{"path":"/etc/passwd"}"#,
            "paths are relative to the project root",
        ),
        ("inspect_asset", r#"{"path":"missing.bin"}"#, "cannot read"),
        ("check_project", "{}", "has no Cargo.toml"),
        (
            "check_project",
            r#"{"project":"../elsewhere"}"#,
            "paths are relative",
        ),
    ] {
        let result = client.call(tool, arguments);
        assert!(is_error(&result), "{tool} {arguments}: {result:?}");
        assert!(
            first_text(&result).contains(expected),
            "{tool} {arguments}: {}",
            first_text(&result)
        );
        assert_eq!(structured(&result, "ok"), Some(&Tree::Bool(false)));
    }
    // A null argument list is an empty one.
    let result = client.modern(
        "tools/call",
        r#"{"name":"list_templates","arguments":null}"#,
    );
    assert!(result.get("result").is_some(), "{result:?}");
    let unknown = client.modern("tools/call", r#"{"name":"rm_rf"}"#);
    assert_eq!(code(&unknown), Some(-32602));
    assert!(error_text(&unknown).contains("Unknown tool: rm_rf"));
    let nameless = client.modern("tools/call", "{}");
    assert_eq!(code(&nameless), Some(-32602));
    let scalar = client.modern("tools/call", r#"{"name":"engine_info","arguments":3}"#);
    assert!(is_error(scalar.get("result").expect("result")));
    client.finish();
}

#[test]
fn confinement_names_the_rule_a_path_broke() {
    use renew_mcp::tools::confine;
    let root = scratch("confine");
    fs::create_dir_all(root.join("assets/deep")).expect("dirs");
    assert_eq!(confine(&root, "").expect("root"), root);
    assert_eq!(confine(&root, "./").expect("root"), root);
    assert_eq!(confine(&root, ".").expect("root"), root);
    assert_eq!(
        confine(&root, "./assets/deep").expect("inside"),
        confine(&root, "assets/deep").expect("inside")
    );
    // A path that does not exist yet is judged by its nearest real parent.
    assert!(confine(&root, "assets/new/file.png").is_ok());
    let error = confine(&root, "../x").expect_err("outside");
    assert!(
        error.contains("`../x`") && error.contains("project root"),
        "{error}"
    );
    let error = confine(&root.join("no-such-root"), "a").expect_err("unreadable root");
    assert!(error.contains("cannot be read"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_link_leading_out_of_the_root_is_refused() {
    use renew_mcp::tools::confine;
    let root = scratch("links");
    let outside = scratch("links-outside");
    std::os::unix::fs::symlink(&outside, root.join("way-out")).expect("symlink");
    let error = confine(&root, "way-out/secret.txt").expect_err("a link out");
    assert!(error.contains("leads outside the project root"), "{error}");
}

#[test]
fn projects_are_created_built_run_and_captured() {
    let root = scratch("projects");
    let mut cfg = config(&root);
    cfg.engine = None;
    let mut client = Client::start(cfg);

    let created = client.call(
        "create_project",
        r#"{"name":"made","template":"headless","engine":"git","rev":"v9.9.9","directory":"games"}"#,
    );
    assert!(!is_error(&created), "{created:?}");
    assert!(root.join("games/made/Cargo.toml").is_file());
    let again = client.call(
        "create_project",
        r#"{"name":"made","directory":"games","engine":"git"}"#,
    );
    assert!(is_error(&again));
    assert!(first_text(&again).contains("exists and is not empty"));

    let project = game(&root, "fake");
    let relative = r#"{"project":"fake"}"#;
    let checked = client.call("check_project", relative);
    assert!(!is_error(&checked), "{checked:?}");
    assert_eq!(
        structured(&checked, "verb").and_then(Tree::as_str),
        Some("check")
    );
    let built = client.call(
        "build_project",
        r#"{"project":"fake","release":true,"timeout_secs":600}"#,
    );
    assert!(!is_error(&built), "{built:?}");
    assert_eq!(
        structured(&built, "executables").map(|e| e.elements().len()),
        Some(1)
    );

    let run = client.call(
        "run_headless",
        r#"{"project":"fake","ticks":40,"seed":5,"features":["extra"]}"#,
    );
    assert_eq!(
        structured(&run, "digest").and_then(Tree::as_str),
        Some("0000000000009c45")
    );
    assert_eq!(structured(&run, "ticks").and_then(Tree::as_u64), Some(40));

    let repeated = client.call(
        "determinism_check",
        r#"{"project":"fake","runs":3,"ticks":10}"#,
    );
    assert!(!is_error(&repeated), "{repeated:?}");
    assert_eq!(
        structured(&repeated, "deterministic"),
        Some(&Tree::Bool(true))
    );
    assert_eq!(
        structured(&repeated, "digests").map(|d| d.elements().len()),
        Some(3)
    );

    fs::write(project.join("mode.txt"), "differ").expect("mode");
    let differing = client.call("determinism_check", relative);
    assert!(
        is_error(&differing),
        "a run that disagrees with itself is an error result"
    );
    assert_eq!(
        structured(&differing, "deterministic"),
        Some(&Tree::Bool(false))
    );
    fs::write(project.join("mode.txt"), "").expect("mode");

    let shot = client.call(
        "capture_screenshot",
        r#"{"project":"fake","ticks":3,"width":64,"height":32,"seed":2,"features":["extra"],"out":"pictures/shot.png"}"#,
    );
    assert!(!is_error(&shot), "{shot:?}");
    let image = shot
        .get("content")
        .expect("content")
        .elements()
        .iter()
        .find(|item| item.get("type").and_then(Tree::as_str) == Some("image"))
        .cloned()
        .expect("an image item");
    assert_eq!(
        image.get("mimeType").and_then(Tree::as_str),
        Some("image/png")
    );
    let data = image.get("data").and_then(Tree::as_str).expect("data");
    assert_eq!(data, renew_mcp::wire::base64(&PNG));
    assert!(root.join("pictures/shot.png").is_file());
    let default_out = client.call("capture_screenshot", relative);
    assert!(!is_error(&default_out), "{default_out:?}");
    assert!(project.join("target/renew-mcp/shot.png").is_file());

    // A picture too large to return inline is described instead.
    fs::write(project.join("mode.txt"), "bigshot").expect("mode");
    let big = client.call("capture_screenshot", relative);
    assert!(!is_error(&big), "{big:?}");
    let items = big.get("content").expect("content").elements().to_vec();
    assert!(
        items
            .iter()
            .all(|item| item.get("type").and_then(Tree::as_str) != Some("image"))
    );
    assert!(
        items.iter().any(|item| item
            .get("text")
            .and_then(Tree::as_str)
            .is_some_and(|text| text.contains("more than the 8388608 returned inline"))),
        "{items:?}"
    );
    fs::write(project.join("mode.txt"), "").expect("mode");

    fs::create_dir_all(project.join("src")).expect("src");
    fs::write(
        project.join("src/main.rs"),
        "fn main() {}\n#[cfg(test)]\nmod t {\n#[test] fn passes() {}\n#[test] fn named_other() {}\n}\n",
    )
    .expect("tests");
    let tested = client.call("test_project", r#"{"project":"fake","filter":"passes"}"#);
    assert!(!is_error(&tested), "{tested:?}");
    assert_eq!(
        structured(&tested, "passed").and_then(Tree::as_u64),
        Some(1)
    );
    client.finish();
}

#[test]
fn the_asset_tools_run_through_the_task_module() {
    let root = scratch("assets");
    fs::create_dir_all(root.join("images")).expect("dirs");
    fs::write(root.join("images/dot.png"), PNG).expect("png");
    fs::write(
        root.join("floor.obj"),
        "v -5 0 -5\nv 5 0 -5\nv 5 0 5\nv -5 0 5\nf 1 3 2\nf 1 4 3\n",
    )
    .expect("obj");
    fs::write(root.join("not-a-font.ttf"), b"words").expect("font");
    let mut client = Client::start(config(&root));

    let texture = client.call(
        "process_texture",
        r#"{"from":"images/dot.png","out":"out/dot.dds","resize":"4x4","mips":true,"compress":"bc1","linear":true}"#,
    );
    assert!(!is_error(&texture), "{texture:?}");
    assert_eq!(
        structured(&texture, "levels").and_then(Tree::as_u64),
        Some(3)
    );
    assert_eq!(
        structured(&texture, "width").and_then(Tree::as_u64),
        Some(4)
    );

    let atlas = client.call(
        "pack_atlas",
        r#"{"from":"images","out":"out/atlas.png","max_size":64,"padding":2,"table":"out/atlas.json"}"#,
    );
    assert!(!is_error(&atlas), "{atlas:?}");
    assert!(root.join("out/atlas.json").is_file());
    let escaped = client.call(
        "pack_atlas",
        r#"{"from":"images","out":"a.png","table":"../t.json"}"#,
    );
    assert!(is_error(&escaped));

    let font = client.call(
        "bake_font",
        r#"{"from":"not-a-font.ttf","out":"out/font.png","size":24,"mode":"sdf","chars":"AB","atlas":"64x64","spread":3,"table":"out/glyphs.json"}"#,
    );
    assert!(is_error(&font), "a file of words is not a font");
    assert!(
        first_text(&font).contains("not-a-font.ttf"),
        "{}",
        first_text(&font)
    );
    let escaped = client.call("bake_font", r#"{"from":"x","out":"y","table":"../t.json"}"#);
    assert!(
        first_text(&escaped).contains("leads outside")
            || first_text(&escaped).contains("paths are relative")
    );

    let nav = client.call(
        "bake_navmesh",
        r#"{"from":"floor.obj","out":"out/nav.obj","cell_size":0.5,"cell_height":0.25,"agent_radius":0.5,"agent_height":2,"max_climb":0.5,"max_slope":40}"#,
    );
    assert!(!is_error(&nav), "{nav:?}");
    assert!(
        structured(&nav, "polygons")
            .and_then(Tree::as_u64)
            .unwrap_or(0)
            >= 1
    );

    let imported = client.call(
        "import_model",
        r#"{"from":"floor.obj","out":"out/floor.model"}"#,
    );
    assert!(!is_error(&imported), "{imported:?}");
    assert_eq!(
        structured(&imported, "output").and_then(Tree::as_str),
        Some("cooked")
    );
    let blob = client.call(
        "import_model",
        r#"{"from":"floor.obj","out":"out/floor.blob","cooked":false}"#,
    );
    assert_eq!(
        structured(&blob, "output").and_then(Tree::as_str),
        Some("mesh-blob")
    );

    let pack = client.call(
        "build_pack",
        r#"{"from":"images","out":"out/images.pack","codec":"rle"}"#,
    );
    assert!(!is_error(&pack), "{pack:?}");
    assert_eq!(structured(&pack, "entries").and_then(Tree::as_u64), Some(1));
    let default_codec = client.call(
        "build_pack",
        r#"{"from":"images","out":"out/default.pack"}"#,
    );
    assert_eq!(
        structured(&default_codec, "codec").and_then(Tree::as_str),
        Some("lz4")
    );

    let inspected = client.call("inspect_asset", r#"{"path":"out/images.pack"}"#);
    assert!(!is_error(&inspected), "{inspected:?}");
    assert_eq!(
        structured(&inspected, "file_format").and_then(Tree::as_str),
        Some("indexed-pack")
    );
    client.finish();
}

#[test]
fn only_so_many_calls_run_at_once_and_a_cancelled_one_gets_no_answer() {
    let root = scratch("concurrency");
    let project = game(&root, "slow");
    fs::write(project.join("mode.txt"), "sleep").expect("mode");
    let mut cfg = config(&root);
    cfg.max_concurrent = 1;
    let mut client = Client::start(cfg);

    // Build once so the long call spends its time in the game.
    let built = client.call("build_project", r#"{"project":"slow"}"#);
    assert!(!is_error(&built), "{built:?}");

    let slow_id = client.next;
    client.next += 1;
    client.line(&format!(
        r#"{{"jsonrpc":"2.0","id":{slow_id},"method":"tools/call","params":{{"name":"run_headless","arguments":{{"project":"slow"}},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":"tok"}}}}}}"#
    ));
    // The same id while it is running is refused; another call is told to wait.
    let duplicate = format!(
        r#"{{"jsonrpc":"2.0","id":{slow_id},"method":"tools/call","params":{{"name":"engine_info","arguments":{{}},{MODERN}}}}}"#
    );
    client.line(&duplicate);
    let busy = client.call("engine_info", "{}");
    assert!(is_error(&busy), "{busy:?}");
    assert!(
        first_text(&busy).contains("1 tool calls are already running"),
        "{}",
        first_text(&busy)
    );
    let messages = client.messages();
    assert!(
        messages
            .iter()
            .any(|m| code(m) == Some(-32600) && error_text(m).contains("still running")),
        "{messages:?}"
    );

    client.line(&format!(
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{slow_id}}}}}"#
    ));
    // The cancelled call ends with no response; the server then serves again.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let after = client.call("engine_info", "{}");
        if !is_error(&after) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the cancelled call never released its slot"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let messages = client.finish();
    assert!(
        messages.iter().all(
            |m| m.get("id").and_then(Tree::as_u64) != Some(slow_id) || m.get("error").is_some()
        ),
        "a cancelled request was answered"
    );
}

#[test]
fn a_call_over_its_time_limit_is_stopped_and_progress_is_reported() {
    let root = scratch("limits");
    let project = game(&root, "slow");
    fs::write(project.join("mode.txt"), "sleep").expect("mode");
    let mut client = Client::start(config(&root));

    // A call that sets a progress token and a log level hears about the
    // build while it runs.
    let id = client.next;
    client.next += 1;
    client.line(&format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"check_project","arguments":{{"project":"slow"}},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"io.modelcontextprotocol/logLevel":"info","progressToken":7}}}}}}"#
    ));
    let response = client.response(id);
    assert!(response.get("result").is_some());
    let messages = client.messages();
    let progress: Vec<&Tree> = messages
        .iter()
        .filter(|m| m.get("method").and_then(Tree::as_str) == Some("notifications/progress"))
        .collect();
    assert!(!progress.is_empty(), "{messages:?}");
    assert_eq!(
        progress[0]
            .get("params")
            .and_then(|p| p.get("progressToken"))
            .and_then(Tree::as_u64),
        Some(7)
    );
    assert!(
        progress[0]
            .get("params")
            .and_then(|p| p.get("message"))
            .and_then(Tree::as_str)
            .is_some_and(|text| !text.is_empty()),
        "{progress:?}"
    );
    assert!(messages.iter().any(|m| {
        m.get("method").and_then(Tree::as_str) == Some("notifications/message")
            && m.get("params")
                .and_then(|p| p.get("level"))
                .and_then(Tree::as_str)
                == Some("info")
    }));

    let slow = client.call("run_headless", r#"{"project":"slow","timeout_secs":2}"#);
    assert!(is_error(&slow), "{slow:?}");
    assert!(
        first_text(&slow).contains("killed after"),
        "{}",
        first_text(&slow)
    );
    client.finish();
}

#[test]
fn closing_the_input_stops_a_running_call_and_the_server_ends() {
    let root = scratch("eof-during-call");
    let project = game(&root, "slow");
    fs::write(project.join("mode.txt"), "sleep").expect("mode");
    let mut client = Client::start(config(&root));
    let built = client.call("build_project", r#"{"project":"slow"}"#);
    assert!(!is_error(&built), "{built:?}");

    let id = client.next;
    client.next += 1;
    client.line(&format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"run_headless","arguments":{{"project":"slow"}},{MODERN}}}}}"#
    ));
    // Give the worker time to start the game, then hang up.
    std::thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    let messages = client.finish();
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the server waited out a sixty-second game"
    );
    assert!(
        messages
            .iter()
            .all(|m| m.get("id").and_then(Tree::as_u64) != Some(id)),
        "a call stopped by the hang-up is not answered"
    );
}

#[test]
fn a_result_cut_inside_a_multibyte_character_is_cut_before_it() {
    let root = scratch("multibyte-cut");
    let engine_dir = root.join("engine");
    fs::create_dir_all(&engine_dir).expect("engine dir");
    fs::write(
        engine_dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    // Two crates whose one doc line is far longer than a result may be:
    // the cut lands inside a two-byte character in one of them.
    for (name, prefix) in [("even", ""), ("odd", "a")] {
        let krate = engine_dir.join("crates").join(name);
        fs::create_dir_all(krate.join("src")).expect("dirs");
        fs::write(
            krate.join("Cargo.toml"),
            format!("[package]\nname = \"renew-{name}\"\ndescription = \"d\"\n"),
        )
        .expect("manifest");
        fs::write(
            krate.join("src/lib.rs"),
            format!(
                "/// {prefix}{}\npub fn f() {{\n}}\n",
                "\u{e9}".repeat(60_000)
            ),
        )
        .expect("lib");
    }
    let mut cfg = config(&root);
    cfg.engine = Some(engine_dir);
    let mut client = Client::start(cfg);
    for name in ["even", "odd"] {
        let result = client.call("crate_api", &format!(r#"{{"crate":"{name}"}}"#));
        let text = first_text(&result);
        assert!(text.contains("more bytes)"), "{name}");
        assert!(text.len() < 100_100, "{name}: {}", text.len());
    }
    client.finish();
}

#[test]
fn every_path_argument_is_confined() {
    let root = scratch("path-arguments");
    fs::write(
        root.join("Cargo.toml"),
        "[package]
name = \"holder\"
version = \"0.1.0\"
",
    )
    .expect("manifest");
    let mut client = Client::start(config(&root));
    for (tool, arguments) in [
        ("create_project", r#"{"name":"x","directory":"../up"}"#),
        ("run_headless", r#"{"project":"../up"}"#),
        ("capture_screenshot", r#"{"out":"../up.png"}"#),
        ("import_model", r#"{"from":"../up","out":"o"}"#),
        ("import_model", r#"{"from":"i","out":"../up"}"#),
        ("process_texture", r#"{"from":"../up","out":"o.png"}"#),
        ("process_texture", r#"{"from":"i.png","out":"../up.png"}"#),
        ("pack_atlas", r#"{"from":"../up","out":"o.png"}"#),
        ("pack_atlas", r#"{"from":"d","out":"../up.png"}"#),
        ("bake_font", r#"{"from":"../up","out":"o.png"}"#),
        ("bake_font", r#"{"from":"f.ttf","out":"../up.png"}"#),
        ("bake_navmesh", r#"{"from":"../up","out":"o.obj"}"#),
        ("bake_navmesh", r#"{"from":"m.obj","out":"../up.obj"}"#),
        ("build_pack", r#"{"from":"../up","out":"o.pack"}"#),
        ("build_pack", r#"{"from":"d","out":"../up.pack"}"#),
        ("inspect_asset", r#"{"path":"../up"}"#),
    ] {
        let result = client.call(tool, arguments);
        assert!(is_error(&result), "{tool} {arguments}: {result:?}");
        assert!(
            first_text(&result).contains("`..` segments are not allowed"),
            "{tool} {arguments}: {}",
            first_text(&result)
        );
    }
    assert!(!root.join("..").join("up.png").exists());
    client.finish();
}

#[test]
fn tool_failures_name_the_input_that_caused_them() {
    let root = scratch("tool-failures");
    let mut client = Client::start(config(&root));
    for (tool, arguments, expected) in [
        (
            "build_pack",
            r#"{"from":"nowhere","out":"o.pack"}"#,
            "is not a directory",
        ),
        (
            "import_model",
            r#"{"from":"missing.obj","out":"o.model"}"#,
            "cannot read",
        ),
        // The word `help` parses as a request for help, not a crate name.
        (
            "crate_api",
            r#"{"crate":"help"}"#,
            "parsed to a help request",
        ),
        // A number beyond every integer is still range-checked, as a float.
        (
            "bake_font",
            r#"{"from":"f","out":"o","size":18446744073709551615}"#,
            "a number from 4 to 512",
        ),
        (
            "bake_font",
            r#"{"from":"f","out":"o","size":-5}"#,
            "a number from 4 to 512",
        ),
        // No table asked for: the call is built without one and then fails
        // on the file it names.
        (
            "bake_font",
            r#"{"from":"missing.ttf","out":"o.png"}"#,
            "cannot read",
        ),
        (
            "pack_atlas",
            r#"{"from":"missing","out":"o.png"}"#,
            "is not a directory",
        ),
        (
            "bake_navmesh",
            r#"{"from":"missing.obj","out":"o.obj"}"#,
            "cannot read",
        ),
        (
            "process_texture",
            r#"{"from":"missing.png","out":"o.png"}"#,
            "cannot read",
        ),
    ] {
        let result = client.call(tool, arguments);
        assert!(is_error(&result), "{tool}: {result:?}");
        assert!(
            first_text(&result).contains(expected),
            "{tool}: {}",
            first_text(&result)
        );
    }
    client.finish();
}

#[test]
fn engine_information_is_found_when_the_server_is_not_told_where() {
    use renew_cli::tasks::{Limits, Quiet};
    use renew_mcp::tools::{Env, call, catalog};

    let root = scratch("engine-info-direct");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"holder\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let env = Env {
        root: root.clone(),
        engine: None,
        limits: Limits::default(),
    };
    let tools = catalog();
    let tool = tools
        .iter()
        .find(|tool| tool.name == "engine_info")
        .expect("engine_info");
    let called = call(tool, &Tree::object(), &env, &mut Quiet);
    let outcome = called.outcome.expect("answers");
    assert!(
        outcome.text.contains("holds a Cargo project"),
        "{}",
        outcome.text
    );
    assert!(
        outcome.text.contains("engine checkout: ") && !outcome.text.contains("not found"),
        "the checkout this server was built from is found: {}",
        outcome.text
    );
}

#[test]
fn engines_without_purposes_or_crates_are_still_listed() {
    let root = scratch("catalog-corners");
    let engine_dir = root.join("engine");
    let krate = engine_dir.join("crates/plain");
    fs::create_dir_all(krate.join("src")).expect("dirs");
    fs::write(
        engine_dir.join("Cargo.toml"),
        "[workspace]\nmembers = []\n\n[workspace.metadata.renew]\nengine = true\n",
    )
    .expect("workspace manifest");
    fs::write(
        krate.join("Cargo.toml"),
        "[package]\nname = \"renew-plain\"\ndescription = \"Only a description.\"\n",
    )
    .expect("manifest");
    let mut cfg = config(&root);
    cfg.engine = Some(engine_dir.clone());
    let mut client = Client::start(cfg);
    let listed = client.modern("resources/list", "{}");
    let resources = listed
        .get("result")
        .and_then(|r| r.get("resources"))
        .expect("resources")
        .elements()
        .to_vec();
    let readme = resources
        .iter()
        .find(|r| r.get("uri").and_then(Tree::as_str) == Some("renew://crate/plain/readme"))
        .expect("the crate is listed");
    assert_eq!(
        readme.get("description").and_then(Tree::as_str),
        Some("Only a description.")
    );
    client.finish();

    // An engine whose crates cannot be listed offers only the fixed resources.
    fs::remove_dir_all(engine_dir.join("crates")).expect("remove crates");
    let mut cfg = config(&root);
    cfg.engine = Some(engine_dir);
    let mut client = Client::start(cfg);
    let listed = client.modern("resources/list", "{}");
    let uris: Vec<String> = listed
        .get("result")
        .and_then(|r| r.get("resources"))
        .expect("resources")
        .elements()
        .iter()
        .filter_map(|r| r.get("uri").and_then(Tree::as_str).map(str::to_string))
        .collect();
    assert!(
        uris.iter().all(|uri| !uri.starts_with("renew://crate/")),
        "{uris:?}"
    );
    assert!(uris.contains(&"renew://guide/getting-started".to_string()));
    client.finish();
}
