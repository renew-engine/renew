//! The tools: their definitions as `tools/list` returns them, argument
//! checking, and each one's call into the `renew` library.
//!
//! Every path argument is relative to the project root and goes through
//! the asset system's path gate (`renew_assets::rooted_path`) and then a
//! check that the real path, links resolved, is still under the root.

use std::path::{Path, PathBuf};

use renew_cli::cli::{self, Parsed};
use renew_cli::tasks::{self, Context, Observer, Outcome, TaskError};
use renew_json::tree::{Number, Tree};

use crate::wire::{object, text};

/// Where a tool call runs.
#[derive(Clone, Debug)]
pub struct Env {
    /// Every path is confined to this directory.
    pub root: PathBuf,
    /// The engine checkout, when known.
    pub engine: Option<PathBuf>,
    /// Child-process bounds for this call.
    pub limits: tasks::Limits,
}

impl Env {
    fn context(&self) -> Context {
        Context {
            cwd: self.root.clone(),
            limits: self.limits,
            engine: self.engine.clone(),
        }
    }
}

/// How a property is described in a schema.
enum Kind {
    Str,
    Int(i64, i64),
    Num(f64, f64),
    Bool,
    Enum(&'static [&'static str]),
    StrList,
}

struct Prop {
    name: &'static str,
    kind: Kind,
    description: &'static str,
    required: bool,
}

const fn prop(name: &'static str, kind: Kind, description: &'static str) -> Prop {
    Prop {
        name,
        kind,
        description,
        required: false,
    }
}

const fn needed(name: &'static str, kind: Kind, description: &'static str) -> Prop {
    Prop {
        name,
        kind,
        description,
        required: true,
    }
}

/// What a tool does to the machine, for the client's annotations.
#[derive(Clone, Copy)]
struct Effects {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
}

const READS: Effects = Effects {
    read_only: true,
    destructive: false,
    idempotent: true,
};
const WRITES: Effects = Effects {
    read_only: false,
    destructive: false,
    idempotent: true,
};
const CREATES: Effects = Effects {
    read_only: false,
    destructive: false,
    idempotent: false,
};
/// Writes a file the caller names, replacing one already there.
const OVERWRITES: Effects = Effects {
    read_only: false,
    destructive: true,
    idempotent: true,
};

/// One tool.
pub struct Tool {
    pub name: &'static str,
    title: &'static str,
    description: &'static str,
    props: Vec<Prop>,
    effects: Effects,
}

const PROJECT: Prop = prop(
    "project",
    Kind::Str,
    "The game project's directory, relative to the server's root (default: the root itself).",
);
const TIMEOUT: Prop = prop(
    "timeout_secs",
    Kind::Int(1, 3600),
    "Stop the build or run after this many seconds (default: the server's limit).",
);
const FEATURES: Prop = prop(
    "features",
    Kind::StrList,
    "Cargo features to build the project with.",
);
const TICKS: Prop = prop("ticks", Kind::Int(1, 1_000_000), "Simulation ticks to run.");
const SEED: Prop = prop("seed", Kind::Int(0, i64::MAX), "The run's seed.");

/// Every tool, in the order `tools/list` returns them.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "the catalogue is data: one entry per tool"
)]
pub fn catalog() -> Vec<Tool> {
    vec![
        Tool {
            name: "engine_info",
            title: "Engine information",
            description: "Reports the renew engine version, the engine checkout this server reads \
                          documentation from, the project root it is confined to, and whether \
                          that root holds a Cargo project.",
            props: vec![],
            effects: READS,
        },
        Tool {
            name: "list_crates",
            title: "List engine crates",
            description: "Lists the engine's crates with each one's purpose, maturity \
                          (bootstrap, internal, stable), whether it is a deterministic \
                          simulation crate, and its cargo features.",
            props: vec![],
            effects: READS,
        },
        Tool {
            name: "search_docs",
            title: "Search engine documentation",
            description: "Searches every engine crate's README and API summary for lines \
                          containing all the given terms (case-insensitive); README matches \
                          come first, at most 60.",
            props: vec![needed(
                "query",
                Kind::Str,
                "Words that must all appear on a line.",
            )],
            effects: READS,
        },
        Tool {
            name: "crate_api",
            title: "Crate README and API summary",
            description: "Returns one engine crate's README and an API summary: its public \
                          declarations grouped by source file, each with the first line of its \
                          doc comment.",
            props: vec![needed(
                "crate",
                Kind::Str,
                "The crate name, with or without the `renew-` prefix (e.g. `app`, `renew-render`).",
            )],
            effects: READS,
        },
        Tool {
            name: "list_templates",
            title: "List project templates",
            description: "Lists the project templates create_project can instantiate (3d, 2d, \
                          ui, headless) with a one-line description of each.",
            props: vec![],
            effects: READS,
        },
        Tool {
            name: "create_project",
            title: "Create a game project",
            description: "Creates a new game project directory from a template under the \
                          server's root: Cargo.toml, src/main.rs, README.md, AGENTS.md, \
                          CLAUDE.md, .mcp.json and .gitignore. Refuses a target directory that \
                          exists and is not empty.",
            props: vec![
                needed(
                    "name",
                    Kind::Str,
                    "Package and directory name: letters, digits, `-` and `_`, starting with a letter.",
                ),
                prop(
                    "template",
                    Kind::Enum(&["3d", "2d", "ui", "headless"]),
                    "Default 3d.",
                ),
                prop(
                    "directory",
                    Kind::Str,
                    "Where to create it, relative to the root (default: the root).",
                ),
                prop(
                    "engine",
                    Kind::Enum(&["path", "git"]),
                    "Depend on the engine checkout by path (default when the server knows one) or on the git repository.",
                ),
                prop(
                    "rev",
                    Kind::Str,
                    "With engine=git: the tag or commit to pin.",
                ),
            ],
            effects: CREATES,
        },
        Tool {
            name: "check_project",
            title: "Check a project",
            description: "Runs `cargo check --all-targets` on the project and returns the \
                          errors and warnings (at most 50, each with file, line and the \
                          compiler's rendering, cut to 4000 characters).",
            props: vec![PROJECT, TIMEOUT],
            effects: WRITES,
        },
        Tool {
            name: "build_project",
            title: "Build a project",
            description: "Runs `cargo build --all-targets` on the project and returns the \
                          errors and warnings (at most 50) and the executables built.",
            props: vec![
                PROJECT,
                prop("release", Kind::Bool, "Build with the release profile."),
                TIMEOUT,
            ],
            effects: WRITES,
        },
        Tool {
            name: "test_project",
            title: "Test a project",
            description: "Runs `cargo test` on the project and returns the passed, failed and \
                          ignored counts, the names of failing tests, compile diagnostics, and \
                          the end of the test output when something failed.",
            props: vec![
                PROJECT,
                prop(
                    "filter",
                    Kind::Str,
                    "Run only tests whose name contains this.",
                ),
                TIMEOUT,
            ],
            effects: WRITES,
        },
        Tool {
            name: "run_headless",
            title: "Run headless",
            description: "Builds the project and runs it with `--headless --ticks N --json` (no \
                          window, no GPU, synthetic clock), returning the run report: ticks, \
                          seed, the simulation digest, wall time, and the end of the game's own \
                          output.",
            props: vec![PROJECT, TICKS, SEED, FEATURES, TIMEOUT],
            effects: WRITES,
        },
        Tool {
            name: "capture_screenshot",
            title: "Capture a screenshot",
            description: "Builds the project, runs it in capture mode (`--shot`), which \
                          simulates N ticks and renders the last one offscreen on the GPU, and \
                          returns the PNG as image content together with its path, size and \
                          the run's digest.",
            props: vec![
                PROJECT,
                prop(
                    "ticks",
                    Kind::Int(1, 1_000_000),
                    "Ticks to simulate first (default 120).",
                ),
                prop(
                    "width",
                    Kind::Int(16, 4096),
                    "Picture width in pixels (default 960).",
                ),
                prop(
                    "height",
                    Kind::Int(16, 4096),
                    "Picture height in pixels (default 540).",
                ),
                SEED,
                prop(
                    "out",
                    Kind::Str,
                    "Where to write the PNG, relative to the root (default target/renew-mcp/shot.png in the project).",
                ),
                FEATURES,
                TIMEOUT,
            ],
            effects: WRITES,
        },
        Tool {
            name: "determinism_check",
            title: "Check determinism",
            description: "Builds the project and runs it headless several times with the same \
                          seed and tick count, reporting each run's digest and whether they \
                          all agree.",
            props: vec![
                PROJECT,
                prop(
                    "ticks",
                    Kind::Int(1, 1_000_000),
                    "Ticks per run (default 600).",
                ),
                prop(
                    "runs",
                    Kind::Int(2, 8),
                    "How many runs to compare (default 2).",
                ),
                SEED,
                FEATURES,
                TIMEOUT,
            ],
            effects: WRITES,
        },
        Tool {
            name: "import_model",
            title: "Import a model",
            description: "Reads a model (glTF, GLB, OBJ, STL, PLY) and writes the engine's \
                          cooked model (hierarchy, materials, skins, clips) or, with \
                          cooked=false, the single-mesh blob. Overwrites `out`.",
            props: vec![
                needed("from", Kind::Str, "The model, relative to the root."),
                needed("out", Kind::Str, "The file to write, relative to the root."),
                prop(
                    "cooked",
                    Kind::Bool,
                    "Write the cooked model (default true).",
                ),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "process_texture",
            title: "Process a texture",
            description: "Decodes an image (PNG, JPEG, TGA, BMP, QOI, HDR, EXR, DDS, KTX2), \
                          optionally resizes it, builds a mip chain and block-compresses it, \
                          and writes it in the format the output extension names (.png .tga \
                          .bmp .qoi .hdr .exr .dds). Overwrites `out`.",
            props: vec![
                needed("from", Kind::Str, "The image, relative to the root."),
                needed("out", Kind::Str, "The file to write, relative to the root."),
                prop("resize", Kind::Str, "WIDTHxHEIGHT to resize to first."),
                prop(
                    "mips",
                    Kind::Bool,
                    "Write the whole mip chain (needs .dds).",
                ),
                prop(
                    "compress",
                    Kind::Enum(&["bc1", "bc3", "bc4", "bc5"]),
                    "Block compression (needs .dds).",
                ),
                prop(
                    "linear",
                    Kind::Bool,
                    "Treat the pixels as linear data rather than sRGB colour.",
                ),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "pack_atlas",
            title: "Pack an image atlas",
            description: "Packs every PNG, JPEG, TGA, BMP and QOI image under a directory into \
                          one atlas PNG and returns each image's rectangle; optionally writes \
                          the rectangle table as JSON. Overwrites its outputs.",
            props: vec![
                needed(
                    "from",
                    Kind::Str,
                    "The directory of images, relative to the root.",
                ),
                needed(
                    "out",
                    Kind::Str,
                    "The atlas PNG to write, relative to the root.",
                ),
                prop(
                    "max_size",
                    Kind::Int(16, 16384),
                    "The largest atlas side to try (default 4096).",
                ),
                prop(
                    "padding",
                    Kind::Int(0, 64),
                    "Empty pixels between images (default 1).",
                ),
                prop(
                    "table",
                    Kind::Str,
                    "Also write the rectangle table here, relative to the root.",
                ),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "bake_font",
            title: "Bake a font atlas",
            description: "Rasterises a set of characters from a TrueType or OpenType font into \
                          an atlas PNG (coverage, signed distance field, or multi-channel \
                          distance field) and returns each glyph's rectangle and metrics; \
                          optionally writes them as JSON. Overwrites its outputs.",
            props: vec![
                needed("from", Kind::Str, "The font file, relative to the root."),
                needed(
                    "out",
                    Kind::Str,
                    "The atlas PNG to write, relative to the root.",
                ),
                prop("size", Kind::Num(4.0, 512.0), "Pixels per em (default 32)."),
                prop(
                    "mode",
                    Kind::Enum(&["coverage", "sdf", "msdf"]),
                    "What each texel stores (default coverage).",
                ),
                prop(
                    "chars",
                    Kind::Str,
                    "The characters to bake (default printable ASCII).",
                ),
                prop(
                    "atlas",
                    Kind::Str,
                    "Atlas WIDTHxHEIGHT in texels (default 512x512).",
                ),
                prop(
                    "spread",
                    Kind::Num(1.0, 64.0),
                    "Distance-field range in texels (default 4).",
                ),
                prop(
                    "table",
                    Kind::Str,
                    "Also write the glyph table here, relative to the root.",
                ),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "bake_navmesh",
            title: "Bake a navigation mesh",
            description: "Voxel-bakes a navigation mesh from a model's triangles (every node \
                          placed in world space) for an agent of the given size, writes the \
                          walkable polygons as OBJ, and returns polygon and vertex counts, the \
                          walkable area and the bounds. Overwrites `out`.",
            props: vec![
                needed("from", Kind::Str, "The level model, relative to the root."),
                needed(
                    "out",
                    Kind::Str,
                    "The OBJ file to write, relative to the root.",
                ),
                prop(
                    "cell_size",
                    Kind::Num(0.001, 1000.0),
                    "Voxel width, metres (default 0.25).",
                ),
                prop(
                    "cell_height",
                    Kind::Num(0.001, 1000.0),
                    "Voxel height, metres (default 0.125).",
                ),
                prop(
                    "agent_radius",
                    Kind::Num(0.001, 1000.0),
                    "Agent radius, metres (default 0.4).",
                ),
                prop(
                    "agent_height",
                    Kind::Num(0.001, 1000.0),
                    "Agent height, metres (default 2).",
                ),
                prop(
                    "max_climb",
                    Kind::Num(0.001, 1000.0),
                    "Highest step, metres (default 0.4).",
                ),
                prop(
                    "max_slope",
                    Kind::Int(0, 89),
                    "Steepest walkable slope, degrees (default 45).",
                ),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "build_pack",
            title: "Build an asset pack",
            description: "Packs every file under a directory into an indexed asset pack, \
                          compressing entries with LZ4 (default), RLE or not at all; LZ4 packs \
                          are what the app framework's AssetsPlugin::pack mounts. Overwrites \
                          `out`.",
            props: vec![
                needed(
                    "from",
                    Kind::Str,
                    "The directory to pack, relative to the root.",
                ),
                needed(
                    "out",
                    Kind::Str,
                    "The pack file to write, relative to the root.",
                ),
                prop("codec", Kind::Enum(&["lz4", "rle", "none"]), "Default lz4."),
            ],
            effects: OVERWRITES,
        },
        Tool {
            name: "inspect_asset",
            title: "Inspect an asset file",
            description: "Identifies a file by its content (image, texture, WAV audio, model, \
                          cooked model, font, asset pack) and reports what it holds: \
                          dimensions and pixel format, audio format and duration, triangle and \
                          node counts, glyph count, pack entries.",
            props: vec![needed("path", Kind::Str, "The file, relative to the root.")],
            effects: READS,
        },
    ]
}

impl Tool {
    /// The definition `tools/list` returns.
    #[must_use]
    pub fn definition(&self) -> Tree {
        let mut properties = Vec::new();
        let mut required = Vec::new();
        for prop in &self.props {
            let mut schema = vec![("description", text(prop.description))];
            match &prop.kind {
                Kind::Str => schema.push(("type", text("string"))),
                Kind::Int(min, max) => {
                    schema.push(("type", text("integer")));
                    schema.push(("minimum", Tree::Number(Number::Int(*min))));
                    schema.push(("maximum", Tree::Number(Number::Int(*max))));
                }
                Kind::Num(min, max) => {
                    schema.push(("type", text("number")));
                    schema.push(("minimum", Tree::Number(Number::Float(*min))));
                    schema.push(("maximum", Tree::Number(Number::Float(*max))));
                }
                Kind::Bool => schema.push(("type", text("boolean"))),
                Kind::Enum(values) => {
                    schema.push(("type", text("string")));
                    schema.push((
                        "enum",
                        Tree::Array(values.iter().map(|v| text(*v)).collect()),
                    ));
                }
                Kind::StrList => {
                    schema.push(("type", text("array")));
                    schema.push(("items", object(vec![("type", text("string"))])));
                }
            }
            properties.push((prop.name.to_string(), object(schema)));
            if prop.required {
                required.push(text(prop.name));
            }
        }
        let mut input = vec![
            ("type", text("object")),
            ("properties", Tree::Object(properties)),
            ("additionalProperties", Tree::Bool(false)),
        ];
        if !required.is_empty() {
            input.push(("required", Tree::Array(required)));
        }
        object(vec![
            ("name", text(self.name)),
            ("title", text(self.title)),
            ("description", text(self.description)),
            ("inputSchema", object(input)),
            (
                "annotations",
                object(vec![
                    ("title", text(self.title)),
                    ("readOnlyHint", Tree::Bool(self.effects.read_only)),
                    ("destructiveHint", Tree::Bool(self.effects.destructive)),
                    ("idempotentHint", Tree::Bool(self.effects.idempotent)),
                    ("openWorldHint", Tree::Bool(false)),
                ]),
            ),
        ])
    }

    /// Check `arguments` against the schema: no unknown keys, types and
    /// ranges as declared, required keys present.
    fn check(&self, arguments: &Tree) -> Result<(), String> {
        let members = match arguments {
            Tree::Object(members) => members,
            Tree::Null => return self.check(&Tree::object()),
            _ => return Err("arguments must be an object".to_string()),
        };
        for (key, value) in members {
            let Some(prop) = self.props.iter().find(|prop| prop.name == key) else {
                return Err(format!("`{key}` is not an argument of {}", self.name));
            };
            let fits = match (&prop.kind, value) {
                (Kind::Str, Tree::String(_)) | (Kind::Bool, Tree::Bool(_)) => true,
                (Kind::Int(min, max), Tree::Number(number)) => {
                    integer(number).is_some_and(|n| n >= *min && n <= *max)
                }
                (Kind::Num(min, max), Tree::Number(number)) => {
                    let n = float(number);
                    n >= *min && n <= *max
                }
                (Kind::Enum(values), Tree::String(given)) => values.contains(&given.as_str()),
                (Kind::StrList, Tree::Array(items)) => {
                    items.len() <= 32 && items.iter().all(|item| matches!(item, Tree::String(_)))
                }
                _ => false,
            };
            if !fits {
                let wanted = match &prop.kind {
                    Kind::Str => "a string".to_string(),
                    Kind::Bool => "true or false".to_string(),
                    Kind::Int(min, max) => format!("an integer from {min} to {max}"),
                    Kind::Num(min, max) => format!("a number from {min} to {max}"),
                    Kind::Enum(values) => format!("one of {}", values.join(", ")),
                    Kind::StrList => "an array of at most 32 strings".to_string(),
                };
                return Err(format!("`{key}` must be {wanted}"));
            }
        }
        for prop in self.props.iter().filter(|prop| prop.required) {
            if !members.iter().any(|(key, _)| key == prop.name) {
                return Err(format!("{} needs `{}`", self.name, prop.name));
            }
        }
        Ok(())
    }
}

fn integer(number: &Number) -> Option<i64> {
    match number {
        Number::Int(n) => Some(*n),
        Number::UInt(n) => i64::try_from(*n).ok(),
        Number::Float(f) => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "checked to be whole and in range first"
            )]
            let whole = *f as i64;
            (f.fract() == 0.0 && f.abs() < 9.0e15).then_some(whole)
        }
    }
}

#[expect(clippy::cast_precision_loss, reason = "a schema range check")]
fn float(number: &Number) -> f64 {
    match number {
        Number::Int(n) => *n as f64,
        Number::UInt(n) => *n as f64,
        Number::Float(f) => *f,
    }
}

/// `relative` under `root`, through the asset system's path gate, with
/// links resolved and checked to stay under the root.
///
/// # Errors
///
/// A sentence naming the rule the path broke.
pub fn confine(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let trimmed = relative.trim();
    let joined = if trimmed.is_empty() || trimmed == "." || trimmed == "./" {
        root.to_path_buf()
    } else {
        let cleaned = trimmed.strip_prefix("./").unwrap_or(trimmed);
        renew_assets::rooted_path(root, cleaned).map_err(|error| {
            format!("`{relative}`: {error} (paths are relative to the project root)")
        })?
    };
    // A link inside the root could still lead out of it: resolve the
    // deepest part of the path that exists and check where it really is.
    let real_root = root
        .canonicalize()
        .map_err(|error| format!("the root {} cannot be read: {error}", root.display()))?;
    let mut existing = joined.as_path();
    loop {
        if existing.exists() {
            let real = existing
                .canonicalize()
                .map_err(|error| format!("`{relative}` cannot be resolved: {error}"))?;
            if !real.starts_with(&real_root) {
                return Err(format!("`{relative}` leads outside the project root"));
            }
            break;
        }
        match existing.parent() {
            Some(parent) => existing = parent,
            None => break,
        }
    }
    Ok(joined)
}

/// What a tool call produced.
pub struct Called {
    pub outcome: Result<Outcome, String>,
}

/// Arguments as typed reads.
struct Args<'a>(&'a Tree);

impl Args<'_> {
    fn str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Tree::as_str)
    }

    fn int(&self, key: &str) -> Option<i64> {
        match self.0.get(key) {
            Some(Tree::Number(number)) => integer(number),
            _ => None,
        }
    }

    fn num(&self, key: &str) -> Option<f64> {
        match self.0.get(key) {
            Some(Tree::Number(number)) => Some(float(number)),
            _ => None,
        }
    }

    fn flag(&self, key: &str) -> Option<bool> {
        match self.0.get(key) {
            Some(Tree::Bool(flag)) => Some(*flag),
            _ => None,
        }
    }

    fn list(&self, key: &str) -> Vec<String> {
        match self.0.get(key) {
            Some(Tree::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(ToString::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Run `words` through the `renew` parser and task module.
fn run_argv(words: &[String], env: &Env, observer: &mut dyn Observer) -> Result<Outcome, String> {
    let parsed = cli::parse(words).map_err(|error| error.to_string())?;
    let Parsed::Run(invocation) = parsed else {
        return Err("the arguments parsed to a help request".to_string());
    };
    tasks::run(&invocation, &env.context(), observer).map_err(|error: TaskError| error.0)
}

fn path_arg(env: &Env, args: &Args<'_>, key: &str, default: &str) -> Result<PathBuf, String> {
    confine(&env.root, args.str(key).unwrap_or(default))
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

/// The project-level flags every build-and-run tool shares.
fn project_argv(command: &str, env: &Env, args: &Args<'_>) -> Result<Vec<String>, String> {
    let project = path_arg(env, args, "project", ".")?;
    if !project.join("Cargo.toml").is_file() {
        return Err(format!(
            "{} has no Cargo.toml; pass `project` (relative to the root) or create one with create_project",
            project.display()
        ));
    }
    let mut words = vec![
        command.to_string(),
        "--project".to_string(),
        display(&project),
    ];
    if let Some(secs) = args.int("timeout_secs") {
        words.extend(["--timeout".to_string(), secs.to_string()]);
    }
    Ok(words)
}

fn push_value(words: &mut Vec<String>, flag: &str, value: Option<String>) {
    if let Some(value) = value {
        words.push(flag.to_string());
        words.push(value);
    }
}

/// Call `name` with `arguments`.
#[must_use]
pub fn call(tool: &Tool, arguments: &Tree, env: &Env, observer: &mut dyn Observer) -> Called {
    let outcome = tool
        .check(arguments)
        .and_then(|()| dispatch(tool.name, &Args(arguments), env, observer));
    Called { outcome }
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per tool; each arm is a short translation"
)]
fn dispatch(
    name: &str,
    args: &Args<'_>,
    env: &Env,
    observer: &mut dyn Observer,
) -> Result<Outcome, String> {
    let own = ToString::to_string;
    match name {
        "engine_info" => Ok(engine_info(env)),
        "list_crates" => run_argv(&[own("doc")], env, observer),
        "search_docs" => run_argv(
            &[
                own("doc"),
                own("--search"),
                args.str("query").unwrap_or_default().to_string(),
            ],
            env,
            observer,
        ),
        "crate_api" => run_argv(
            &[
                own("doc"),
                args.str("crate").unwrap_or_default().to_string(),
            ],
            env,
            observer,
        ),
        "list_templates" => run_argv(&[own("templates")], env, observer),
        "create_project" => {
            let directory = path_arg(env, args, "directory", ".")?;
            let mut words = vec![
                own("new"),
                args.str("name").unwrap_or_default().to_string(),
                own("--path"),
                display(&directory),
            ];
            push_value(&mut words, "--template", args.str("template").map(own));
            push_value(&mut words, "--engine", args.str("engine").map(own));
            push_value(&mut words, "--rev", args.str("rev").map(own));
            run_argv(&words, env, observer)
        }
        "check_project" => {
            let mut words = project_argv("compile", env, args)?;
            words.push(own("--check"));
            run_argv(&words, env, observer)
        }
        "build_project" => {
            let mut words = project_argv("compile", env, args)?;
            if args.flag("release") == Some(true) {
                words.push(own("--release"));
            }
            run_argv(&words, env, observer)
        }
        "test_project" => {
            let mut words = project_argv("project-test", env, args)?;
            push_value(&mut words, "--filter", args.str("filter").map(own));
            run_argv(&words, env, observer)
        }
        "run_headless" | "determinism_check" => {
            let mut words = project_argv("headless", env, args)?;
            push_value(
                &mut words,
                "--ticks",
                args.int("ticks").map(|n| n.to_string()),
            );
            push_value(
                &mut words,
                "--seed",
                args.int("seed").map(|n| n.to_string()),
            );
            if name == "determinism_check" {
                words.push(own("--repeat"));
                words.push(args.int("runs").unwrap_or(2).to_string());
            }
            for features in args.list("features") {
                words.extend([own("--features"), features]);
            }
            run_argv(&words, env, observer)
        }
        "capture_screenshot" => {
            let mut words = project_argv("shot", env, args)?;
            let project = path_arg(env, args, "project", ".")?;
            let out = match args.str("out") {
                Some(out) => confine(&env.root, out)?,
                None => project.join("target").join("renew-mcp").join("shot.png"),
            };
            words.extend([own("--out"), display(&out)]);
            push_value(
                &mut words,
                "--ticks",
                args.int("ticks").map(|n| n.to_string()),
            );
            let (width, height) = (
                args.int("width").unwrap_or(960),
                args.int("height").unwrap_or(540),
            );
            words.extend([own("--size"), format!("{width}x{height}")]);
            push_value(
                &mut words,
                "--seed",
                args.int("seed").map(|n| n.to_string()),
            );
            for features in args.list("features") {
                words.extend([own("--features"), features]);
            }
            run_argv(&words, env, observer)
        }
        "import_model" => {
            let from = path_arg(env, args, "from", "")?;
            let out = path_arg(env, args, "out", "")?;
            tasks::media::import_model(&from, &out, args.flag("cooked").unwrap_or(true))
                .map_err(|error| error.0)
        }
        "process_texture" => {
            let mut words = vec![
                own("texture"),
                own("--from"),
                display(&path_arg(env, args, "from", "")?),
                own("--out"),
                display(&path_arg(env, args, "out", "")?),
            ];
            push_value(&mut words, "--resize", args.str("resize").map(own));
            push_value(&mut words, "--compress", args.str("compress").map(own));
            if args.flag("mips") == Some(true) {
                words.push(own("--mips"));
            }
            if args.flag("linear") == Some(true) {
                words.push(own("--linear"));
            }
            run_argv(&words, env, observer)
        }
        "pack_atlas" => {
            let mut words = vec![
                own("atlas"),
                own("--from"),
                display(&path_arg(env, args, "from", "")?),
                own("--out"),
                display(&path_arg(env, args, "out", "")?),
            ];
            if let Some(size) = args.int("max_size") {
                words.extend([own("--max-size"), format!("{size}x{size}")]);
            }
            push_value(
                &mut words,
                "--padding",
                args.int("padding").map(|n| n.to_string()),
            );
            if let Some(table) = args.str("table") {
                words.extend([own("--table"), display(&confine(&env.root, table)?)]);
            }
            run_argv(&words, env, observer)
        }
        "bake_font" => {
            let mut words = vec![
                own("font-bake"),
                own("--from"),
                display(&path_arg(env, args, "from", "")?),
                own("--out"),
                display(&path_arg(env, args, "out", "")?),
            ];
            push_value(
                &mut words,
                "--size",
                args.num("size").map(|n| n.to_string()),
            );
            push_value(&mut words, "--mode", args.str("mode").map(own));
            push_value(&mut words, "--chars", args.str("chars").map(own));
            push_value(&mut words, "--atlas", args.str("atlas").map(own));
            push_value(
                &mut words,
                "--spread",
                args.num("spread").map(|n| n.to_string()),
            );
            if let Some(table) = args.str("table") {
                words.extend([own("--table"), display(&confine(&env.root, table)?)]);
            }
            run_argv(&words, env, observer)
        }
        "bake_navmesh" => {
            let mut words = vec![
                own("navmesh-bake"),
                own("--from"),
                display(&path_arg(env, args, "from", "")?),
                own("--out"),
                display(&path_arg(env, args, "out", "")?),
            ];
            for (key, flag) in [
                ("cell_size", "--cell-size"),
                ("cell_height", "--cell-height"),
                ("agent_radius", "--agent-radius"),
                ("agent_height", "--agent-height"),
                ("max_climb", "--max-climb"),
            ] {
                push_value(&mut words, flag, args.num(key).map(|n| n.to_string()));
            }
            push_value(
                &mut words,
                "--max-slope",
                args.int("max_slope").map(|n| n.to_string()),
            );
            run_argv(&words, env, observer)
        }
        "build_pack" => {
            let from = path_arg(env, args, "from", "")?;
            let out = path_arg(env, args, "out", "")?;
            tasks::media::build_pack(&from, &out, args.str("codec").unwrap_or("lz4"))
                .map_err(|error| error.0)
        }
        "inspect_asset" => run_argv(
            &[
                own("asset-info"),
                own("--from"),
                display(&path_arg(env, args, "path", "")?),
            ],
            env,
            observer,
        ),
        other => Err(format!("no tool `{other}`")),
    }
}

fn engine_info(env: &Env) -> Outcome {
    use renew_cli::json::Value;

    let engine = env
        .engine
        .clone()
        .or_else(|| tasks::project::engine_root(&env.context()));
    let has_project = env.root.join("Cargo.toml").is_file();
    let crate_count = engine
        .as_deref()
        .and_then(|engine| tasks::docs::crates(engine).ok())
        .map_or(0, |crates| crates.len());
    let version = env!("CARGO_PKG_VERSION");
    let text_summary = format!(
        "renew {version}; engine checkout: {}; project root: {} ({}); {} engine crates documented\n",
        engine.as_ref().map_or_else(
            || "not found".to_string(),
            |path| path.display().to_string()
        ),
        env.root.display(),
        if has_project {
            "holds a Cargo project"
        } else {
            "no Cargo.toml"
        },
        crate_count
    );
    Outcome::ok(
        text_summary,
        vec![
            (
                "engine_version".to_string(),
                Value::String(version.to_string()),
            ),
            (
                "engine_checkout".to_string(),
                engine.map_or(Value::Null, |path| {
                    Value::String(path.display().to_string())
                }),
            ),
            (
                "project_root".to_string(),
                Value::String(env.root.display().to_string()),
            ),
            ("root_has_project".to_string(), Value::Bool(has_project)),
            (
                "crates".to_string(),
                Value::Number(i64::try_from(crate_count).unwrap_or(i64::MAX)),
            ),
            (
                "protocol_versions".to_string(),
                Value::Array(
                    crate::SUPPORTED_VERSIONS
                        .iter()
                        .map(|version| Value::String((*version).to_string()))
                        .collect(),
                ),
            ),
            (
                "offline_builds".to_string(),
                Value::Bool(env.limits.offline),
            ),
            (
                "timeout_secs".to_string(),
                Value::Number(i64::try_from(env.limits.timeout.as_secs()).unwrap_or(i64::MAX)),
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_outside_the_root_are_refused() {
        let root = std::env::temp_dir().join(format!("renew-mcp-confine-{}", std::process::id()));
        std::fs::create_dir_all(root.join("assets")).expect("scratch");
        assert!(confine(&root, "assets/a.png").is_ok());
        assert!(confine(&root, ".").is_ok());
        for bad in [
            "../x",
            "/etc/passwd",
            "C:/Windows",
            "a/../../x",
            "\\\\host\\share",
            "NUL",
        ] {
            assert!(confine(&root, bad).is_err(), "{bad} was accepted");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn arguments_are_checked_against_the_schema() {
        let tools = catalog();
        let shot = tools
            .iter()
            .find(|tool| tool.name == "capture_screenshot")
            .expect("listed");
        let good = Tree::parse(br#"{"ticks": 10, "width": 320}"#).expect("json");
        assert!(shot.check(&good).is_ok());
        for bad in [
            r#"{"ticks": -1}"#,
            r#"{"ticks": "10"}"#,
            r#"{"shell": "rm -rf /"}"#,
            r#"{"width": 1.5}"#,
            "[1]",
        ] {
            let tree = Tree::parse(bad.as_bytes()).expect("json");
            assert!(shot.check(&tree).is_err(), "{bad} was accepted");
        }
        let search = tools
            .iter()
            .find(|tool| tool.name == "search_docs")
            .expect("listed");
        assert!(search.check(&Tree::object()).is_err(), "query is required");
    }

    #[test]
    fn every_definition_has_a_closed_object_schema() {
        for tool in catalog() {
            let definition = tool.definition();
            let schema = definition.get("inputSchema").expect("schema");
            assert_eq!(schema.get("type").and_then(Tree::as_str), Some("object"));
            assert!(matches!(
                schema.get("additionalProperties"),
                Some(Tree::Bool(false))
            ));
            assert!(
                tool.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_')
            );
        }
    }
}
