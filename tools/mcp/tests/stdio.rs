//! The server as a client sees it: spawned, spoken to over stdio.
//!
//! One session drives both protocol eras: a `server/discover` carrying
//! this revision's per-request metadata, then the earlier revisions'
//! `initialize` handshake, `tools/list`, and `tools/call` for engine
//! information, a project scaffold in a temporary directory, a headless
//! run, and a capture whose PNG is decoded here. The capture needs a
//! GPU; set `RENEW_MCP_TEST_NO_GPU=1` to skip that one call. On a
//! machine with no GPU runtime or no adapter the capture is skipped and
//! says why, except where `RENEW_GOLDEN` is set: a lane that sets it
//! exists to run what needs a device, so there the skip is a failure.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use renew_json::tree::Tree;

struct Session {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

impl Session {
    fn start(root: &Path, target: &Path) -> Result<Self, String> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_renew-mcp"))
            .arg("--root")
            .arg(root)
            .arg("--timeout-secs")
            .arg("1800")
            // The scaffolded project is a workspace of its own, and cargo
            // resolves it for every target. A machine whose cache holds
            // only what the engine needed for its own target cannot do
            // that offline, so the test lets it fetch; the server's own
            // default stays offline.
            .arg("--allow-network")
            // A build directory of the test's own, kept between runs, so
            // the engine compiles once and not inside anyone else's.
            .env("CARGO_TARGET_DIR", target)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("cannot start the server: {error}"))?;
        let input = child.stdin.take().ok_or("no stdin")?;
        let output = BufReader::new(child.stdout.take().ok_or("no stdout")?);
        Ok(Self {
            child,
            input: Some(input),
            output,
            next_id: 1,
        })
    }

    fn send(&mut self, message: &str) -> Result<(), String> {
        let input = self.input.as_mut().ok_or("stdin is closed")?;
        input
            .write_all(format!("{message}\n").as_bytes())
            .and_then(|()| input.flush())
            .map_err(|error| format!("write: {error}"))
    }

    /// Send a request and return its response, skipping notifications.
    fn request(&mut self, method: &str, params: &str) -> Result<Tree, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        ))?;
        loop {
            let mut line = String::new();
            let read = self
                .output
                .read_line(&mut line)
                .map_err(|error| format!("read: {error}"))?;
            if read == 0 {
                return Err(format!("the server closed its output waiting for {method}"));
            }
            let message = Tree::parse(line.trim_end().as_bytes())
                .map_err(|error| format!("not JSON ({error}): {line}"))?;
            if message.get("id").and_then(Tree::as_u64) == Some(id) {
                return Ok(message);
            }
            if message.get("method").is_none() {
                return Err(format!("a response to another request: {line}"));
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: &str) -> Result<Tree, String> {
        let response = self.request(
            "tools/call",
            &format!(r#"{{"name":"{tool}","arguments":{arguments}}}"#),
        )?;
        let result = response
            .get("result")
            .ok_or_else(|| format!("{tool}: no result: {}", response.to_compact()))?;
        if matches!(result.get("isError"), Some(Tree::Bool(true))) {
            return Err(format!("{tool} failed: {}", result.to_compact()));
        }
        Ok(result.clone())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing standard input ends the server normally, which is what
        // lets an instrumented binary write its coverage profile; a
        // server that does not stop is killed after a grace period.
        drop(self.input.take());
        for _ in 0..100 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn structured<'a>(result: &'a Tree, key: &str) -> Option<&'a Tree> {
    result
        .get("structuredContent")
        .and_then(|content| content.get(key))
}

fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    let value = |c: u8| -> Result<u32, String> {
        Ok(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(format!("not base64: {}", char::from(c))),
        })
    };
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 length is not a multiple of 4".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        let mut triple = 0_u32;
        for (index, &c) in chunk.iter().enumerate() {
            triple <<= 6;
            if index < 4 - pad {
                triple |= value(c)?;
            }
        }
        let decoded = triple.to_be_bytes();
        out.extend_from_slice(&decoded[1..4 - pad]);
    }
    Ok(out)
}

fn scratch() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("renew-mcp-stdio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|error| format!("a scratch directory: {error}"))?;
    Ok(dir)
}

fn test_target() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(
            || std::env::temp_dir().join("renew-mcp-test-build"),
            PathBuf::from,
        )
        .join("renew-mcp-test-projects")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one session, driven in the order a client would"
)]
fn a_client_scaffolds_runs_and_captures_a_project() {
    let root = scratch().expect("scratch");
    let mut session = Session::start(&root, &test_target()).expect("the server starts");

    // This revision: per-request metadata, no handshake.
    let discover = session
        .request(
            "server/discover",
            r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}"#,
        )
        .expect("discover answers");
    let result = discover.get("result").expect("a result");
    assert_eq!(
        result.get("resultType").and_then(Tree::as_str),
        Some("complete")
    );
    assert!(
        result
            .get("capabilities")
            .and_then(|c| c.get("tools"))
            .is_some()
    );
    assert!(result.get("ttlMs").is_some());

    // An unknown revision is refused by name, with the supported list.
    let refused = session
        .request(
            "tools/list",
            r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"1999-01-01","io.modelcontextprotocol/clientCapabilities":{}}}"#,
        )
        .expect("an answer");
    assert_eq!(
        refused
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Tree::as_i64),
        Some(-32022)
    );

    // Malformed input gets an error and the session goes on.
    session.send("{not json").expect("write");
    let mut line = String::new();
    session.output.read_line(&mut line).expect("a reply");
    assert!(line.contains("-32700"), "{line}");

    // The earlier revisions: initialize, then plain requests.
    let init = session
        .request(
            "initialize",
            r#"{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}"#,
        )
        .expect("initialize answers");
    let init = init.get("result").expect("a result");
    assert_eq!(
        init.get("protocolVersion").and_then(Tree::as_str),
        Some("2025-11-25")
    );
    session
        .send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .expect("write");
    let ping = session.request("ping", "{}").expect("ping answers");
    assert!(ping.get("result").is_some());

    let list = session
        .request("tools/list", "{}")
        .expect("tools/list answers");
    let names: Vec<String> = list
        .get("result")
        .and_then(|r| r.get("tools"))
        .map(|tools| {
            tools
                .elements()
                .iter()
                .filter_map(|tool| {
                    tool.get("name")
                        .and_then(Tree::as_str)
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    for wanted in [
        "engine_info",
        "create_project",
        "run_headless",
        "capture_screenshot",
        "determinism_check",
        "build_pack",
    ] {
        assert!(
            names.iter().any(|name| name == wanted),
            "{wanted} missing from {names:?}"
        );
    }

    let info = session.call("engine_info", "{}").expect("engine_info");
    assert_eq!(
        structured(&info, "engine_version").and_then(Tree::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );

    // Confinement: a path out of the root is refused as a tool error.
    let escape = session
        .request(
            "tools/call",
            r#"{"name":"inspect_asset","arguments":{"path":"../outside.txt"}}"#,
        )
        .expect("an answer");
    assert!(matches!(
        escape.get("result").and_then(|r| r.get("isError")),
        Some(Tree::Bool(true))
    ));

    let created = session
        .call(
            "create_project",
            r#"{"name":"probe","template":"headless"}"#,
        )
        .expect("create_project");
    assert!(
        root.join("probe/Cargo.toml").is_file(),
        "{}",
        created.to_compact()
    );
    assert!(root.join("probe/AGENTS.md").is_file());
    assert!(root.join("probe/.mcp.json").is_file());

    let run = session
        .call("run_headless", r#"{"project":"probe","ticks":120}"#)
        .expect("run_headless");
    let digest = structured(&run, "digest")
        .and_then(Tree::as_str)
        .unwrap_or_default();
    assert_eq!(digest.len(), 16, "{}", run.to_compact());
    assert_eq!(structured(&run, "ticks").and_then(Tree::as_u64), Some(120));

    if std::env::var_os("RENEW_MCP_TEST_NO_GPU").is_none() {
        let answer = session.call(
            "capture_screenshot",
            r#"{"project":"probe","ticks":60,"width":320,"height":180}"#,
        );
        let shot = match answer {
            Ok(shot) => Some(shot),
            Err(error)
                if std::env::var_os("RENEW_GOLDEN").is_none()
                    && (error.contains("no usable GPU runtime")
                        || error.contains("no adapter satisfies")) =>
            {
                eprintln!("SKIP capture_screenshot: this machine cannot render ({error})");
                None
            }
            Err(error) => panic!("capture_screenshot: {error}"),
        };
        if let Some(shot) = shot {
            let image = shot
                .get("content")
                .map(|content| content.elements().to_vec())
                .unwrap_or_default()
                .into_iter()
                .find(|item| item.get("type").and_then(Tree::as_str) == Some("image"))
                .expect("image content");
            assert_eq!(
                image.get("mimeType").and_then(Tree::as_str),
                Some("image/png")
            );
            let picture_bytes =
                decode_base64(image.get("data").and_then(Tree::as_str).unwrap_or_default())
                    .expect("base64");
            let picture = renew_png::read::read(&picture_bytes).expect("the PNG decodes");
            assert_eq!((picture.width, picture.height), (320, 180));
        }
    }

    drop(session);
    let _ = std::fs::remove_dir_all(&root);
}
