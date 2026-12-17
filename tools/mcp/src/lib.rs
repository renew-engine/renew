//! A Model Context Protocol server over stdio for one renew game project.
//!
//! **Protocol revisions.** The server speaks the current revision,
//! `2026-07-28`, in which every request carries its protocol version and
//! client capabilities in `_meta` and there is no handshake
//! (`server/discover` describes the server). It also answers clients of
//! the earlier, handshake-based revisions (`2025-11-25` back to
//! `2024-11-05`): an `initialize` request switches the process to that
//! revision's rules, including `ping` and `logging/setLevel`.
//!
//! **Messages.** One JSON-RPC 2.0 message per line on standard input,
//! each at most [`wire::MAX_MESSAGE_BYTES`]; responses and notifications
//! one per line on standard output; nothing else is written there.
//! Malformed input is answered with a JSON-RPC error and never stops the
//! server. Tool calls run on worker threads (at most
//! [`Config::max_concurrent`] at once), so `notifications/cancelled` is
//! read while a build runs and kills its child process.
//!
//! **Confinement.** Every tool's paths are relative to [`Config::root`]
//! and pass the asset system's path gate; writes land under the root and
//! in cargo's build directory. No tool runs a shell or a command named by
//! the client: the children are cargo and the project's own binary, each
//! with a time limit and an output cap.

pub mod catalog;
pub mod tools;
pub mod wire;

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use renew_cli::tasks::{self, Observer};
use renew_json::tree::{Number, Tree};

use crate::wire::{Line, object, text};

/// The revision this server is written against.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// Revisions served per request, through `_meta`.
pub const MODERN_VERSIONS: [&str; 1] = [PROTOCOL_VERSION];
/// Revisions served after an `initialize` handshake, newest first.
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Every revision this server answers.
pub const SUPPORTED_VERSIONS: [&str; 5] = [
    PROTOCOL_VERSION,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

/// Syslog levels, lowest first, as the protocol names them.
const LEVELS: [&str; 8] = [
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// The JSON-RPC and protocol error codes this server sends.
mod code {
    pub const PARSE: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL: i64 = -32603;
    pub const UNSUPPORTED_VERSION: i64 = -32022;
}

/// How the server runs.
#[derive(Clone, Debug)]
pub struct Config {
    /// The project root every path is confined to.
    pub root: PathBuf,
    /// The engine checkout to read documentation from; found from the
    /// root or the server's own build location when `None`.
    pub engine: Option<PathBuf>,
    /// The longest one build or run may take.
    pub timeout: Duration,
    /// Let cargo download dependencies (off: cargo runs `--offline`).
    pub allow_network: bool,
    /// Tool calls running at once.
    pub max_concurrent: usize,
}

impl Config {
    /// Defaults for a root: 15-minute limit, offline builds, four calls.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            engine: None,
            timeout: Duration::from_mins(15),
            allow_network: false,
            max_concurrent: 4,
        }
    }
}

/// A handshake-era session: what `initialize` agreed.
#[derive(Clone, Debug)]
struct Legacy {
    log_level: Option<usize>,
}

/// Which rules a request is served under.
#[derive(Clone, Debug)]
enum Era {
    /// Per-request metadata, this revision.
    Modern { log_level: Option<usize> },
    /// After `initialize`.
    Legacy { log_level: Option<usize> },
}

impl Era {
    const fn log_level(&self) -> Option<usize> {
        match self {
            Self::Modern { log_level } | Self::Legacy { log_level } => *log_level,
        }
    }
}

/// A protocol error to send back.
struct Failure {
    code: i64,
    message: String,
    data: Option<Tree>,
}

impl Failure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

struct Shared {
    out: Mutex<Box<dyn Write + Send>>,
    config: Config,
    engine: Option<PathBuf>,
    tools: Vec<tools::Tool>,
    prompts: Vec<catalog::Prompt>,
    in_flight: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    legacy: Mutex<Option<Legacy>>,
    running: AtomicUsize,
}

impl Shared {
    /// Write one message as one line. A client that has gone away is not
    /// an error worth stopping for: the input will end next.
    fn send(&self, message: &Tree) {
        let mut line = message.to_compact();
        line.push('\n');
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }

    fn legacy(&self) -> Option<Legacy> {
        self.legacy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn env(&self, timeout: Option<Duration>) -> tools::Env {
        tools::Env {
            root: self.config.root.clone(),
            engine: self.engine.clone(),
            limits: tasks::Limits {
                timeout: timeout.unwrap_or(self.config.timeout),
                output_bytes: 1 << 20,
                offline: !self.config.allow_network,
            },
        }
    }

    fn server_info() -> Tree {
        object(vec![
            ("name", text("renew-mcp")),
            ("title", text("renew")),
            ("version", text(env!("CARGO_PKG_VERSION"))),
        ])
    }

    fn capabilities() -> Tree {
        object(vec![
            ("tools", Tree::object()),
            ("resources", Tree::object()),
            ("prompts", Tree::object()),
            ("logging", Tree::object()),
        ])
    }

    fn instructions(&self) -> String {
        format!(
            "Tools for the renew game project at {}: create a project from a template, check, \
             build and test it with summarised diagnostics, run it headless, capture a \
             screenshot (returned as an image), compare the digests of repeated runs, process \
             assets (models, textures, atlases, fonts, navigation meshes, packs), and read the \
             engine's crate documentation. Paths are relative to that directory; nothing outside \
             it is written except cargo's build output.",
            self.config.root.display()
        )
    }
}

fn response(id: &Tree, result: Tree) -> Tree {
    object(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        ("result", result),
    ])
}

fn error_response(id: &Tree, failure: Failure) -> Tree {
    let mut error = vec![
        ("code", Tree::Number(Number::Int(failure.code))),
        ("message", text(failure.message)),
    ];
    if let Some(data) = failure.data {
        error.push(("data", data));
    }
    object(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        ("error", object(error)),
    ])
}

fn notification(method: &str, params: Tree) -> Tree {
    object(vec![
        ("jsonrpc", text("2.0")),
        ("method", text(method)),
        ("params", params),
    ])
}

/// A result object, decorated for the era: this revision's results carry
/// `resultType` and the server's identity, and the listing ones caching
/// hints.
fn finish(mut fields: Vec<(&str, Tree)>, era: &Era, cache_ttl_ms: Option<u64>) -> Tree {
    if let Era::Modern { .. } = era {
        fields.push(("resultType", text("complete")));
        fields.push((
            "_meta",
            object(vec![(META_SERVER_INFO, Shared::server_info())]),
        ));
        if let Some(ttl) = cache_ttl_ms {
            fields.push(("ttlMs", Tree::Number(Number::UInt(ttl))));
            fields.push(("cacheScope", text("private")));
        }
    }
    object(fields)
}

/// A stable text key for a request id.
fn id_key(id: &Tree) -> String {
    id.to_compact()
}

fn valid_id(id: &Tree) -> bool {
    matches!(
        id,
        Tree::String(_) | Tree::Number(Number::Int(_) | Number::UInt(_))
    )
}

/// Serve until the input ends.
///
/// # Errors
///
/// An I/O error reading the input. Every problem with the messages
/// themselves is answered on the output instead.
pub fn serve(
    mut input: impl BufRead,
    output: impl Write + Send + 'static,
    config: Config,
) -> std::io::Result<()> {
    let engine = config.engine.clone().or_else(|| {
        tasks::project::engine_root(&tasks::Context {
            cwd: config.root.clone(),
            limits: tasks::Limits::default(),
            engine: None,
        })
    });
    let shared = Arc::new(Shared {
        out: Mutex::new(Box::new(output)),
        config,
        engine,
        tools: tools::catalog(),
        prompts: catalog::prompts(),
        in_flight: Mutex::new(BTreeMap::new()),
        legacy: Mutex::new(None),
        running: AtomicUsize::new(0),
    });
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let result = loop {
        match wire::read_line(&mut input) {
            Ok(Line::End) => break Ok(()),
            Ok(Line::TooLong) => shared.send(&error_response(
                &Tree::Null,
                Failure::new(code::PARSE, "message longer than 8 MiB; skipped"),
            )),
            Ok(Line::Text(bytes)) => {
                if !bytes.iter().all(u8::is_ascii_whitespace)
                    && let Some(worker) = handle(&shared, &bytes)
                {
                    workers.push(worker);
                }
            }
            Err(error) => break Err(error),
        }
        workers.retain(|worker| !worker.is_finished());
    };
    // The client is gone: stop everything still running, and wait for it,
    // so no child process outlives the server.
    for flag in shared
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
    {
        flag.store(true, Ordering::SeqCst);
    }
    for worker in workers {
        let _ = worker.join();
    }
    result
}

/// Handle one message; a tool call returns the worker running it.
fn handle(shared: &Arc<Shared>, bytes: &[u8]) -> Option<JoinHandle<()>> {
    let message = match Tree::parse(bytes) {
        Ok(message) => message,
        Err(error) => {
            shared.send(&error_response(
                &Tree::Null,
                Failure::new(code::PARSE, format!("not JSON: {error}")),
            ));
            return None;
        }
    };
    if !matches!(message, Tree::Object(_)) {
        shared.send(&error_response(
            &Tree::Null,
            Failure::new(
                code::INVALID_REQUEST,
                "a message must be one JSON-RPC object (batches are not part of MCP)",
            ),
        ));
        return None;
    }
    let id = message.get("id");
    if message.get("jsonrpc").and_then(Tree::as_str) != Some("2.0") {
        let id = id.filter(|id| valid_id(id)).cloned().unwrap_or(Tree::Null);
        shared.send(&error_response(
            &id,
            Failure::new(code::INVALID_REQUEST, "`jsonrpc` must be \"2.0\""),
        ));
        return None;
    }
    let Some(method) = message.get("method").and_then(Tree::as_str) else {
        // A response to a request this server never sends, or noise.
        if message.get("result").is_none() && message.get("error").is_none() {
            let id = id.filter(|id| valid_id(id)).cloned().unwrap_or(Tree::Null);
            shared.send(&error_response(
                &id,
                Failure::new(code::INVALID_REQUEST, "a request needs a string `method`"),
            ));
        }
        return None;
    };
    let empty = Tree::object();
    let params = message.get("params").unwrap_or(&empty);
    let Some(id) = id else {
        notify(shared, method, params);
        return None;
    };
    if !valid_id(id) {
        shared.send(&error_response(
            &Tree::Null,
            Failure::new(code::INVALID_REQUEST, "`id` must be a string or an integer"),
        ));
        return None;
    }
    if !matches!(params, Tree::Object(_)) {
        shared.send(&error_response(
            id,
            Failure::new(code::INVALID_PARAMS, "`params` must be an object"),
        ));
        return None;
    }
    match request(shared, id, method, params) {
        Ok(Reply::Now(result)) => {
            shared.send(&response(id, result));
            None
        }
        Ok(Reply::Later(worker)) => Some(worker),
        Err(failure) => {
            shared.send(&error_response(id, failure));
            None
        }
    }
}

fn notify(shared: &Shared, method: &str, params: &Tree) {
    if method == "notifications/cancelled"
        && let Some(target) = params.get("requestId")
        && valid_id(target)
        && let Some(flag) = shared
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id_key(target))
    {
        flag.store(true, Ordering::SeqCst);
    }
    // `notifications/initialized` and everything else need no action.
}

enum Reply {
    Now(Tree),
    Later(JoinHandle<()>),
}

/// Which era `params` asks for, checked as the revision requires.
fn era_of(shared: &Shared, params: &Tree) -> Result<Era, Failure> {
    let meta = params.get("_meta");
    match meta.and_then(|meta| meta.get(META_VERSION)) {
        Some(Tree::String(version)) => {
            if !MODERN_VERSIONS.contains(&version.as_str()) {
                return Err(Failure {
                    code: code::UNSUPPORTED_VERSION,
                    message: "Unsupported protocol version".to_string(),
                    data: Some(object(vec![
                        (
                            "supported",
                            Tree::Array(MODERN_VERSIONS.iter().map(|v| text(*v)).collect()),
                        ),
                        ("requested", text(version.clone())),
                    ])),
                });
            }
            if !matches!(
                meta.and_then(|meta| meta.get(META_CAPABILITIES)),
                Some(Tree::Object(_))
            ) {
                return Err(Failure::new(
                    code::INVALID_PARAMS,
                    format!("`_meta` must carry `{META_CAPABILITIES}` (an object)"),
                ));
            }
            let log_level = match meta.and_then(|meta| meta.get(META_LOG_LEVEL)) {
                None => None,
                Some(Tree::String(level)) => Some(
                    LEVELS
                        .iter()
                        .position(|known| known == level)
                        .ok_or_else(|| {
                            Failure::new(
                                code::INVALID_PARAMS,
                                format!("unknown log level `{level}`"),
                            )
                        })?,
                ),
                Some(_) => {
                    return Err(Failure::new(
                        code::INVALID_PARAMS,
                        "the log level must be a string",
                    ));
                }
            };
            Ok(Era::Modern { log_level })
        }
        Some(_) => Err(Failure::new(
            code::INVALID_PARAMS,
            format!("`{META_VERSION}` must be a string"),
        )),
        None => match shared.legacy() {
            Some(session) => Ok(Era::Legacy {
                log_level: session.log_level,
            }),
            None => Err(Failure::new(
                code::INVALID_PARAMS,
                format!(
                    "no protocol version: put `{META_VERSION}` (\"{PROTOCOL_VERSION}\") and \
                     `{META_CAPABILITIES}` in `params._meta`, or begin with `initialize` for \
                     revisions {} and earlier",
                    LEGACY_VERSIONS[0]
                ),
            )),
        },
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per method, each a few lines"
)]
fn request(shared: &Arc<Shared>, id: &Tree, method: &str, params: &Tree) -> Result<Reply, Failure> {
    if method == "initialize" {
        return Ok(Reply::Now(initialize(shared, params)?));
    }
    if method == "ping"
        && params
            .get("_meta")
            .and_then(|m| m.get(META_VERSION))
            .is_none()
    {
        return Ok(Reply::Now(Tree::object()));
    }
    let era = era_of(shared, params)?;
    let listing_ttl = Some(300_000);
    let result = match method {
        "ping" => finish(vec![], &era, None),
        "server/discover" => finish(
            vec![
                (
                    "supportedVersions",
                    Tree::Array(MODERN_VERSIONS.iter().map(|v| text(*v)).collect()),
                ),
                ("capabilities", Shared::capabilities()),
                ("instructions", text(shared.instructions())),
            ],
            &era,
            Some(60_000),
        ),
        "tools/list" => finish(
            vec![(
                "tools",
                Tree::Array(shared.tools.iter().map(tools::Tool::definition).collect()),
            )],
            &era,
            listing_ttl,
        ),
        "tools/call" => return call_tool(shared, id, params, era),
        "resources/list" => finish(
            vec![(
                "resources",
                Tree::Array(
                    catalog::resources(shared.engine.as_deref())
                        .iter()
                        .map(catalog::Resource::definition)
                        .collect(),
                ),
            )],
            &era,
            listing_ttl,
        ),
        "resources/templates/list" => finish(
            vec![(
                "resourceTemplates",
                Tree::Array(catalog::resource_templates()),
            )],
            &era,
            listing_ttl,
        ),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Tree::as_str) else {
                return Err(Failure::new(code::INVALID_PARAMS, "`uri` must be a string"));
            };
            let Some((mime, contents)) = catalog::read(uri, shared.engine.as_deref()) else {
                return Err(Failure {
                    code: if matches!(era, Era::Legacy { .. }) {
                        -32002
                    } else {
                        code::INVALID_PARAMS
                    },
                    message: "Resource not found".to_string(),
                    data: Some(object(vec![("uri", text(uri))])),
                });
            };
            finish(
                vec![(
                    "contents",
                    Tree::Array(vec![object(vec![
                        ("uri", text(uri)),
                        ("mimeType", text(mime)),
                        ("text", text(contents)),
                    ])]),
                )],
                &era,
                Some(60_000),
            )
        }
        "prompts/list" => finish(
            vec![(
                "prompts",
                Tree::Array(
                    shared
                        .prompts
                        .iter()
                        .map(catalog::Prompt::definition)
                        .collect(),
                ),
            )],
            &era,
            listing_ttl,
        ),
        "prompts/get" => {
            let Some(name) = params.get("name").and_then(Tree::as_str) else {
                return Err(Failure::new(
                    code::INVALID_PARAMS,
                    "`name` must be a string",
                ));
            };
            let Some(prompt) = shared.prompts.iter().find(|prompt| prompt.name == name) else {
                return Err(Failure::new(
                    code::INVALID_PARAMS,
                    format!("no prompt `{name}`"),
                ));
            };
            let arguments = params.get("arguments");
            let given = |key: &str| -> Option<String> {
                arguments
                    .and_then(|arguments| arguments.get(key))
                    .and_then(Tree::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| value.chars().take(2000).collect())
            };
            let missing = prompt.missing(&given);
            if !missing.is_empty() {
                return Err(Failure::new(
                    code::INVALID_PARAMS,
                    format!("prompt `{name}` needs {}", missing.join(", ")),
                ));
            }
            finish(
                vec![
                    ("description", text(prompt.description())),
                    (
                        "messages",
                        Tree::Array(vec![object(vec![
                            ("role", text("user")),
                            (
                                "content",
                                object(vec![
                                    ("type", text("text")),
                                    ("text", text(prompt.render(&given))),
                                ]),
                            ),
                        ])]),
                    ),
                ],
                &era,
                None,
            )
        }
        "logging/setLevel" if matches!(era, Era::Legacy { .. }) => {
            let Some(level) = params
                .get("level")
                .and_then(Tree::as_str)
                .and_then(|level| LEVELS.iter().position(|known| *known == level))
            else {
                return Err(Failure::new(
                    code::INVALID_PARAMS,
                    "`level` must be a log level name",
                ));
            };
            if let Some(session) = shared
                .legacy
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
            {
                session.log_level = Some(level);
            }
            Tree::object()
        }
        other => {
            return Err(Failure::new(
                code::METHOD_NOT_FOUND,
                format!("method `{other}` is not offered by this server"),
            ));
        }
    };
    Ok(Reply::Now(result))
}

/// The handshake of the earlier revisions.
fn initialize(shared: &Shared, params: &Tree) -> Result<Tree, Failure> {
    let Some(requested) = params.get("protocolVersion").and_then(Tree::as_str) else {
        return Err(Failure::new(
            code::INVALID_PARAMS,
            "`protocolVersion` must be a string",
        ));
    };
    // The requested revision when it is one of the handshake revisions;
    // otherwise the newest of them, which the client may refuse.
    let version = LEGACY_VERSIONS
        .iter()
        .find(|known| **known == requested)
        .copied()
        .unwrap_or(LEGACY_VERSIONS[0]);
    *shared.legacy.lock().unwrap_or_else(PoisonError::into_inner) =
        Some(Legacy { log_level: None });
    Ok(object(vec![
        ("protocolVersion", text(version)),
        ("capabilities", Shared::capabilities()),
        ("serverInfo", Shared::server_info()),
        ("instructions", text(shared.instructions())),
    ]))
}

/// Reports a tool call's progress and log lines back to the client, and
/// answers the task module's "should I stop?".
struct CallObserver {
    shared: Arc<Shared>,
    cancelled: Arc<AtomicBool>,
    token: Option<Tree>,
    log_level: Option<usize>,
    count: u64,
    last: Option<Instant>,
}

impl Observer for CallObserver {
    fn progress(&mut self, message: &str) {
        self.count += 1;
        if self.cancelled.load(Ordering::SeqCst) {
            return;
        }
        // At most five a second: a build prints hundreds of lines.
        if self
            .last
            .is_some_and(|last| last.elapsed() < Duration::from_millis(200))
        {
            return;
        }
        self.last = Some(Instant::now());
        let message: String = message.chars().take(500).collect();
        if let Some(token) = &self.token {
            self.shared.send(&notification(
                "notifications/progress",
                object(vec![
                    ("progressToken", token.clone()),
                    ("progress", Tree::Number(Number::UInt(self.count))),
                    ("message", text(message.clone())),
                ]),
            ));
        }
        // Progress lines are `info`.
        if self.log_level.is_some_and(|level| level <= 1) {
            self.shared.send(&notification(
                "notifications/message",
                object(vec![
                    ("level", text("info")),
                    ("logger", text("renew")),
                    ("data", text(message)),
                ]),
            ));
        }
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// The most text one tool result carries.
const MAX_TEXT: usize = 100_000;
/// The largest picture returned inline.
const MAX_IMAGE_BYTES: usize = 8 << 20;

fn call_tool(shared: &Arc<Shared>, id: &Tree, params: &Tree, era: Era) -> Result<Reply, Failure> {
    let Some(name) = params.get("name").and_then(Tree::as_str) else {
        return Err(Failure::new(
            code::INVALID_PARAMS,
            "`name` must be a string",
        ));
    };
    let Some(index) = shared.tools.iter().position(|tool| tool.name == name) else {
        return Err(Failure::new(
            code::INVALID_PARAMS,
            format!("Unknown tool: {name}"),
        ));
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(Tree::object);
    let key = id_key(id);
    let flag = Arc::new(AtomicBool::new(false));
    {
        let mut in_flight = shared
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if in_flight.contains_key(&key) {
            return Err(Failure::new(
                code::INVALID_REQUEST,
                "a request with this id is still running",
            ));
        }
        if shared.running.load(Ordering::SeqCst) >= shared.config.max_concurrent {
            let busy = tool_result(
                Err(format!(
                    "{} tool calls are already running, the most this server runs at once; try again when one finishes",
                    shared.config.max_concurrent
                )),
                &era,
            );
            return Ok(Reply::Now(busy));
        }
        in_flight.insert(key.clone(), Arc::clone(&flag));
        shared.running.fetch_add(1, Ordering::SeqCst);
    }
    let timeout = arguments
        .get("timeout_secs")
        .and_then(Tree::as_u64)
        .map(Duration::from_secs);
    let token = params
        .get("_meta")
        .and_then(|meta| meta.get("progressToken"))
        .filter(|token| valid_id(token))
        .cloned();
    let shared_worker = Arc::clone(shared);
    let key_on_failure = key.clone();
    let id = id.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("renew-mcp {name}"))
        .spawn(move || {
            let shared = shared_worker;
            let mut observer = CallObserver {
                shared: Arc::clone(&shared),
                cancelled: Arc::clone(&flag),
                token,
                log_level: era.log_level(),
                count: 0,
                last: None,
            };
            let env = shared.env(timeout);
            let tool = &shared.tools[index];
            let called = tools::call(tool, &arguments, &env, &mut observer);
            shared
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            shared.running.fetch_sub(1, Ordering::SeqCst);
            // A cancelled request gets no response.
            if !flag.load(Ordering::SeqCst) {
                shared.send(&response(&id, tool_result(called.outcome, &era)));
            }
        });
    match spawned {
        Ok(worker) => Ok(Reply::Later(worker)),
        Err(error) => {
            shared
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key_on_failure);
            shared.running.fetch_sub(1, Ordering::SeqCst);
            Err(Failure::new(
                code::INTERNAL,
                format!("cannot start a worker: {error}"),
            ))
        }
    }
}

fn cap(text_value: &str) -> String {
    if text_value.len() <= MAX_TEXT {
        return text_value.to_string();
    }
    let mut end = MAX_TEXT;
    while !text_value.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n… ({} more bytes)",
        &text_value[..end],
        text_value.len() - end
    )
}

/// A `tools/call` result: the summary as text, the fields as structured
/// content (also serialised as a second text block for clients that read
/// only text), a picture as image content.
fn tool_result(outcome: Result<tasks::Outcome, String>, era: &Era) -> Tree {
    match outcome {
        Ok(outcome) => {
            let mut fields: Vec<(String, Tree)> = vec![("ok".to_string(), Tree::Bool(outcome.ok))];
            fields.extend(
                outcome
                    .fields
                    .iter()
                    .map(|(key, value)| (key.clone(), wire::tree_of(value))),
            );
            let structured = Tree::Object(fields);
            let serialised = structured.to_compact();
            let mut content = vec![object(vec![
                ("type", text("text")),
                ("text", text(cap(&outcome.text))),
            ])];
            if serialised.len() <= MAX_TEXT {
                content.push(object(vec![
                    ("type", text("text")),
                    ("text", text(serialised)),
                ]));
            }
            if let Some(png) = &outcome.png {
                if png.len() <= MAX_IMAGE_BYTES {
                    content.push(object(vec![
                        ("type", text("image")),
                        ("data", text(wire::base64(png))),
                        ("mimeType", text("image/png")),
                    ]));
                } else {
                    content.push(object(vec![
                        ("type", text("text")),
                        ("text", text(format!(
                            "The picture is {} bytes, more than the {MAX_IMAGE_BYTES} returned inline; it is at the path above.",
                            png.len()
                        ))),
                    ]));
                }
            }
            finish(
                vec![
                    ("content", Tree::Array(content)),
                    ("structuredContent", structured),
                    ("isError", Tree::Bool(!outcome.ok)),
                ],
                era,
                None,
            )
        }
        Err(message) => finish(
            vec![
                (
                    "content",
                    Tree::Array(vec![object(vec![
                        ("type", text("text")),
                        ("text", text(cap(&message))),
                    ])]),
                ),
                (
                    "structuredContent",
                    object(vec![
                        ("ok", Tree::Bool(false)),
                        ("error", text(cap(&message))),
                    ]),
                ),
                ("isError", Tree::Bool(true)),
            ],
            era,
            None,
        ),
    }
}
