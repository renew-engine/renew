//! Argument parsing for the fixed subcommand set.

use core::fmt;

/// The subcommands the binary accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Configure,
    Build,
    Test,
    Bench,
    Run,
    Lint,
    Check,
    Coverage,
    Modules,
    AssetPack,
    AssetInspect,
    AssetImport,
    Doctor,
    Record,
    Replay,
    Determinism,
    UiCompile,
    New,
    Templates,
    Compile,
    ProjectTest,
    Headless,
    Shot,
    Doc,
    Texture,
    Atlas,
    FontBake,
    NavmeshBake,
    AssetInfo,
    ImageInfo,
    AudioInfo,
}

impl Command {
    /// Every subcommand, in the order `usage` lists them.
    pub const ALL: [Self; 31] = [
        Self::Configure,
        Self::Build,
        Self::Test,
        Self::Bench,
        Self::Run,
        Self::Record,
        Self::Replay,
        Self::Lint,
        Self::Check,
        Self::Coverage,
        Self::Modules,
        Self::AssetPack,
        Self::AssetInspect,
        Self::AssetImport,
        Self::UiCompile,
        Self::Determinism,
        Self::Doctor,
        Self::New,
        Self::Templates,
        Self::Compile,
        Self::ProjectTest,
        Self::Headless,
        Self::Shot,
        Self::Doc,
        Self::Texture,
        Self::Atlas,
        Self::FontBake,
        Self::NavmeshBake,
        Self::AssetInfo,
        Self::ImageInfo,
        Self::AudioInfo,
    ];

    /// The name the subcommand is invoked by.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Configure => "configure",
            Self::Build => "build",
            Self::Test => "test",
            Self::Bench => "bench",
            Self::Run => "run",
            Self::Lint => "lint",
            Self::Check => "check",
            Self::Coverage => "coverage",
            Self::Modules => "modules",
            Self::AssetPack => "asset-pack",
            Self::AssetInspect => "asset-inspect",
            Self::AssetImport => "asset-import",
            Self::Doctor => "doctor",
            Self::Record => "record",
            Self::Replay => "replay",
            Self::Determinism => "determinism",
            Self::UiCompile => "ui-compile",
            Self::New => "new",
            Self::Templates => "templates",
            Self::Compile => "compile",
            Self::ProjectTest => "project-test",
            Self::Headless => "headless",
            Self::Shot => "shot",
            Self::Doc => "doc",
            Self::Texture => "texture",
            Self::Atlas => "atlas",
            Self::FontBake => "font-bake",
            Self::NavmeshBake => "navmesh-bake",
            Self::AssetInfo => "asset-info",
            Self::ImageInfo => "image-info",
            Self::AudioInfo => "audio-info",
        }
    }

    /// The flag table of a subcommand whose flags follow its name and
    /// are parsed from a table rather than by the scanner in [`parse`].
    /// `None` for the subcommands the scanner owns.
    #[must_use]
    pub fn spec(self) -> Option<&'static Spec> {
        let spec = match self {
            Self::New => &NEW,
            Self::Templates => &TEMPLATES,
            Self::Compile => &COMPILE,
            Self::ProjectTest => &PROJECT_TEST,
            Self::Headless => &HEADLESS,
            Self::Shot => &SHOT,
            Self::Doc => &DOC,
            Self::Texture => &TEXTURE,
            Self::Atlas => &ATLAS,
            Self::FontBake => &FONT_BAKE,
            Self::NavmeshBake => &NAVMESH_BAKE,
            Self::AssetInfo => &ASSET_INFO,
            Self::ImageInfo => &IMAGE_INFO,
            Self::AudioInfo => &AUDIO_INFO,
            _ => return None,
        };
        Some(spec)
    }

    /// Whether the subcommand names a sample and forwards the rest of
    /// the line to it. These are the subcommands whose flags must come
    /// *before* the sample name.
    #[must_use]
    pub const fn takes_sample(self) -> bool {
        matches!(self, Self::Run | Self::Record | Self::Replay)
    }

    /// Whether the subcommand runs cargo over the whole workspace and so
    /// answers to `--features` and `--all-features` in cargo's own sense,
    /// with the envelope's `coverage` field repeating what was enabled.
    ///
    /// `Lint` belongs here because `cargo clippy` compiles what it lints:
    /// a default-feature run leaves feature-gated code unexamined and
    /// still reports clean, which is the same silent gap the coverage
    /// statement exists to expose on the other verbs.
    #[must_use]
    pub const fn takes_workspace_features(self) -> bool {
        matches!(self, Self::Build | Self::Test | Self::Bench | Self::Lint)
    }

    /// The sample-side flag this subcommand translates to, and the
    /// `renew` flag whose value fills it.
    ///
    /// The pairing is a convention the tool cannot verify — a sample is
    /// free not to honour it — which is why a rejection from the child
    /// is rewritten to name the flag the caller actually typed.
    #[must_use]
    pub const fn trace_flags(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Record => Some(("--output", "--record-trace")),
            Self::Replay => Some(("--input", "--replay-trace")),
            _ => None,
        }
    }

    /// How a missing trace flag is named when the parser reports it —
    /// the flag together with the placeholder for the value it wants,
    /// because [`ParseError::MissingOption`] renders the option text
    /// whole and appends nothing to it.
    #[must_use]
    pub const fn trace_flag_text(self) -> Option<&'static str> {
        match self {
            Self::Record => Some("--output <path>"),
            Self::Replay => Some("--input <path>"),
            _ => None,
        }
    }

    /// One-line description shown in the usage text.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Self::Configure => "verify the toolchain and cargo are present and sane",
            Self::Build => "build the workspace",
            Self::Test => "run the workspace test suite",
            Self::Bench => "run the workspace benchmarks",
            Self::Run => "build and run a workspace sample",
            Self::Lint => "check formatting, then run clippy with warnings denied",
            Self::Check => "verify workspace crate manifests and dependencies",
            Self::Coverage => "hold a coverage report against the exemption manifest",
            Self::Modules => "list every module with its maturity, from the manifests",
            Self::AssetPack => "build an asset pack from a directory of files",
            Self::AssetInspect => "list an asset pack's entries, optionally verifying them",
            Self::AssetImport => "read a model file into the canonical form a pack can store",
            Self::Doctor => "check the development environment",
            Self::Record => "run a sample, writing the input it saw to a file",
            Self::Replay => "run a sample from a recorded input file",
            Self::Determinism => {
                "emit this target's simulation digests, or compare several targets'"
            }
            Self::UiCompile => "compile a text document into the binary form the engine loads",
            Self::New => "create a game project from a template",
            Self::Templates => "list the project templates `new` can instantiate",
            Self::Compile => "check or build a game project, summarising its diagnostics",
            Self::ProjectTest => "run a game project's tests, summarising the results",
            Self::Headless => "build and run a project or sample headless, reporting its digest",
            Self::Shot => "build and run a project or sample in capture mode, writing a PNG",
            Self::Doc => "list the engine crates, print one's README and API, or search them",
            Self::Texture => "convert an image: resize, mip chain, block compression",
            Self::Atlas => "pack a directory of images into one atlas image",
            Self::FontBake => "rasterise a glyph set into an atlas (coverage or distance field)",
            Self::NavmeshBake => "bake a navigation mesh from a model's triangles",
            Self::AssetInfo => "identify a file by its content and report what it holds",
            Self::ImageInfo => "report an image or texture file's header facts",
            Self::AudioInfo => "report a WAV file's facts",
        }
    }

    /// Look a subcommand up by its invocation name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.name() == name)
    }
}

/// A successfully parsed invocation.
// Each bool mirrors one on/off flag of the command line, and the lint is
// counting the flag set, not a design problem: folding them into state
// enums would invent structure the command line does not have.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one bool per command-line switch; the struct mirrors the flag set"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub command: Command,
    pub json: bool,
    /// Bench only (parse enforces): run each benchmark once, without
    /// statistics — the fast run-proof mode CI's bench stage uses.
    pub smoke: bool,
    /// Coverage only (parse enforces, and requires): the `llvm-cov` JSON
    /// export to read.
    pub report: Option<String>,
    /// Run, record and replay (parse enforces, and requires): the sample
    /// to start, named by its binary.
    pub sample: Option<String>,
    /// Run, record and replay: the sample's own command line, verbatim.
    pub sample_args: Vec<String>,
    /// Record and replay only (parse enforces, and requires): the trace
    /// file to write, or to read. One field for both because exactly one
    /// subcommand can be in play, and two would let a caller construct an
    /// invocation naming both.
    pub trace: Option<String>,
    /// `asset-pack` and `asset-inspect` (parse enforces, and requires):
    /// the pack file to write, or to read. `asset-import` writes through
    /// `--out` instead, because what it writes is not a pack.
    pub pack: Option<String>,
    /// `asset-pack`, `ui-compile` and `asset-import` (parse enforces,
    /// and requires): the directory whose files become the pack's
    /// entries, the text document to compile, or the model to read.
    pub from: Option<String>,
    /// `ui-compile` and `asset-import` (parse enforces, and requires):
    /// where the compiled document, or the canonical mesh, is written.
    pub out: Option<String>,
    /// `asset-import` only (parse enforces): the directory an imported
    /// model's images are written into.
    ///
    /// **Absent means none are written.** A model can carry its textures
    /// inside itself, and a command that scattered them beside the blob
    /// because the input happened to hold some would be writing files
    /// nobody asked for. The flag is the asking, and without it the
    /// images are still counted and reported -- so a caller can find out
    /// there are any before deciding where they go.
    pub images: Option<String>,
    /// `asset-inspect` only (parse enforces): also check every payload
    /// against its recorded digest. Off by default because it reads every
    /// byte, where listing reads only the table.
    pub verify: bool,
    /// `determinism` only (parse enforces): the target reports to hold
    /// against each other.
    pub compare: Vec<String>,
    /// `determinism` only (parse enforces): where to write this target's
    /// report. Exactly one of this and [`Invocation::compare`] is set —
    /// the two modes are one subcommand because they are two halves of
    /// one claim, and parsing refuses both together and neither.
    pub emit: Option<String>,
    /// `determinism --emit` only: the target triple the pinned runs are
    /// built and executed for. Absent means the host, which is what
    /// every desktop leg uses.
    ///
    /// **The leg's identity comes from this when it is given**, because
    /// the emitting tool runs on the host while the runs it measures do
    /// not: a leg that read its own `env::consts` would label an
    /// Android run as the desktop that launched it. What the triple
    /// cannot check is that the runs truly executed there — that is the
    /// runner's job, and each lane answers it in the terms its platform
    /// allows: the Android one asserts the attached device's own
    /// architecture, while on an iOS simulator the loader does it, by
    /// refusing outright a binary whose platform does not match.
    pub target: Option<String>,
    /// Run, record, replay — and the verbs that compile the workspace
    /// (build, test, bench, lint): cargo features, each occurrence kept.
    ///
    /// **Cargo's own vocabulary, showing through deliberately.** A
    /// sample's optional capabilities are cargo features, and the one
    /// windowed sample cannot be started at all without naming one — so
    /// the alternative to letting the word through was a per-sample table
    /// mapping invented names onto features, which the sample list is
    /// specifically built to avoid needing (samples are discovered, never
    /// written down).
    ///
    /// On the workspace subcommands the flag means what it means to
    /// cargo, and the envelope's `coverage` field repeats what was
    /// enabled — because a default build can leave feature-gated code
    /// uncompiled while reporting success, and a verdict that does not
    /// say what it covered invites exactly that misreading.
    ///
    /// Repeating accumulates, on the same reasoning as
    /// [`Invocation::compare`]: two occurrences mean the union, and
    /// keeping the last is how a caller silently loses one.
    pub features: Vec<String>,
    /// The workspace-compiling verbs only — build, test, bench, lint
    /// (parse enforces): enable every feature of every workspace member,
    /// the coverage-complete mode a verifier asks for when "green over
    /// what, exactly?" must have the widest answer this tool can give.
    pub all_features: bool,
    /// `asset-pack` only (parse enforces): write the indexed pack format
    /// with this codec (`none`, `rle` or `lz4`). Absent keeps the original
    /// pack format, byte for byte.
    pub codec: Option<String>,
    /// `asset-import` only (parse enforces): write the cooked model
    /// (materials, nodes, skins and clips kept) instead of the canonical
    /// mesh blob.
    pub cooked: bool,
    /// The table-parsed subcommands ([`Command::spec`]): their positional
    /// argument and flags. Empty for every other subcommand.
    pub options: Options,
}

/// One flag of a table-parsed subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlagSpec {
    /// The flag as typed, `--` included.
    pub flag: &'static str,
    /// The placeholder for its value; `None` for a switch.
    pub value: Option<&'static str>,
    /// Parsing refuses the subcommand without it.
    pub required: bool,
    /// Each occurrence is kept; otherwise a second one is refused.
    pub repeatable: bool,
    /// One line for the usage text.
    pub help: &'static str,
}

/// The command line of a table-parsed subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    /// The positional argument's placeholder and whether it is required.
    pub positional: Option<(&'static str, bool)>,
    /// Every flag it accepts.
    pub flags: &'static [FlagSpec],
}

/// What a table-parsed subcommand was given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The positional argument, when the subcommand takes one.
    pub positional: Option<String>,
    /// `(flag, value)` for each valued flag, in command-line order.
    pub values: Vec<(String, String)>,
    /// Each switch given.
    pub switches: Vec<String>,
}

impl Options {
    /// The value of a single-valued flag.
    #[must_use]
    pub fn value(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(name, _)| name == flag)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of a repeatable flag, in order.
    pub fn values_of<'a>(&'a self, flag: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.values
            .iter()
            .filter(move |(name, _)| name == flag)
            .map(|(_, value)| value.as_str())
    }

    /// Whether a switch was given.
    #[must_use]
    pub fn switch(&self, flag: &str) -> bool {
        self.switches.iter().any(|name| name == flag)
    }
}

const fn valued(flag: &'static str, value: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        flag,
        value: Some(value),
        required: false,
        repeatable: false,
        help,
    }
}

const fn needed(flag: &'static str, value: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        flag,
        value: Some(value),
        required: true,
        repeatable: false,
        help,
    }
}

const fn switch(flag: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        flag,
        value: None,
        required: false,
        repeatable: false,
        help,
    }
}

const fn repeated(flag: &'static str, value: &'static str, help: &'static str) -> FlagSpec {
    FlagSpec {
        flag,
        value: Some(value),
        required: false,
        repeatable: true,
        help,
    }
}

const PROJECT_FLAG: FlagSpec = valued(
    "--project",
    "<dir>",
    "the game project's directory (default: the one containing the current directory)",
);
const TIMEOUT_FLAG: FlagSpec = valued(
    "--timeout",
    "<secs>",
    "stop the build or run after this many seconds (default 900)",
);
const FEATURES_FLAG: FlagSpec = repeated(
    "--features",
    "<list>",
    "cargo features to build with (repeatable)",
);

static NEW: Spec = Spec {
    positional: Some(("<name>", true)),
    flags: &[
        valued(
            "--template",
            "<name>",
            "3d, 2d, ui or headless (default 3d); `renew templates` lists them",
        ),
        valued(
            "--path",
            "<dir>",
            "the directory the project directory is created in (default: here)",
        ),
        valued(
            "--engine",
            "<path|git>",
            "how the project names the engine: path dependencies on a checkout, or the git remote",
        ),
        valued(
            "--rev",
            "<rev>",
            "with --engine git: the tag or commit to pin (default: the tag of this tool's version)",
        ),
    ],
};

static TEMPLATES: Spec = Spec {
    positional: None,
    flags: &[],
};

static COMPILE: Spec = Spec {
    positional: None,
    flags: &[
        PROJECT_FLAG,
        switch(
            "--check",
            "type-check only (`cargo check`) instead of building",
        ),
        switch("--release", "build with the release profile"),
        TIMEOUT_FLAG,
    ],
};

static PROJECT_TEST: Spec = Spec {
    positional: None,
    flags: &[
        PROJECT_FLAG,
        valued(
            "--filter",
            "<text>",
            "run only the tests whose name contains this",
        ),
        TIMEOUT_FLAG,
    ],
};

static HEADLESS: Spec = Spec {
    positional: Some(("[<sample>]", false)),
    flags: &[
        PROJECT_FLAG,
        valued("--ticks", "<n>", "simulation ticks to run (default 600)"),
        valued("--seed", "<n>", "the run's seed (default: the game's own)"),
        valued(
            "--repeat",
            "<n>",
            "run this many times and compare the digests (default 1)",
        ),
        FEATURES_FLAG,
        TIMEOUT_FLAG,
    ],
};

static SHOT: Spec = Spec {
    positional: Some(("[<sample>]", false)),
    flags: &[
        needed("--out", "<png>", "where the PNG is written"),
        PROJECT_FLAG,
        valued(
            "--ticks",
            "<n>",
            "ticks to simulate before the picture (default 120)",
        ),
        valued(
            "--size",
            "<WxH>",
            "picture size in pixels (default 1280x720)",
        ),
        valued("--seed", "<n>", "the run's seed (default: the game's own)"),
        FEATURES_FLAG,
        TIMEOUT_FLAG,
    ],
};

static DOC: Spec = Spec {
    positional: Some(("[<crate>]", false)),
    flags: &[valued(
        "--search",
        "<terms>",
        "list README and API lines containing every term",
    )],
};

static TEXTURE: Spec = Spec {
    positional: None,
    flags: &[
        needed(
            "--from",
            "<image>",
            "the image to read (PNG, JPEG, TGA, BMP, QOI, HDR, EXR, DDS, KTX2)",
        ),
        needed(
            "--out",
            "<path>",
            "where to write; the extension picks the format (.png .tga .bmp .qoi .hdr .exr .dds)",
        ),
        valued("--resize", "<WxH>", "resize first (Lanczos-style filter)"),
        switch("--mips", "write the whole mip chain (needs .dds)"),
        valued(
            "--compress",
            "<bc1|bc3|bc4|bc5>",
            "block-compress every level (needs .dds)",
        ),
        switch(
            "--linear",
            "treat the colour as linear data, not sRGB (normal maps, masks)",
        ),
    ],
};

static ATLAS: Spec = Spec {
    positional: None,
    flags: &[
        needed(
            "--from",
            "<dir>",
            "the directory of images to pack (searched recursively)",
        ),
        needed("--out", "<png>", "where the atlas PNG is written"),
        valued(
            "--max-size",
            "<WxH>",
            "the largest atlas to try (default 4096x4096)",
        ),
        valued(
            "--padding",
            "<n>",
            "empty pixels between images (default 1)",
        ),
        valued(
            "--table",
            "<json>",
            "also write the rectangle table to this JSON file",
        ),
    ],
};

static FONT_BAKE: Spec = Spec {
    positional: None,
    flags: &[
        needed("--from", "<font>", "the TrueType / OpenType font"),
        needed("--out", "<png>", "where the atlas PNG is written"),
        valued("--size", "<px>", "pixels per em (default 32)"),
        valued(
            "--mode",
            "<coverage|sdf|msdf>",
            "what each texel stores (default coverage)",
        ),
        valued(
            "--chars",
            "<text>",
            "the characters to bake (default printable ASCII)",
        ),
        valued("--atlas", "<WxH>", "atlas size in texels (default 512x512)"),
        valued(
            "--spread",
            "<n>",
            "distance-field range in texels (default 4)",
        ),
        valued(
            "--table",
            "<json>",
            "also write the glyph table to this JSON file",
        ),
    ],
};

static NAVMESH_BAKE: Spec = Spec {
    positional: None,
    flags: &[
        needed(
            "--from",
            "<model>",
            "the model whose triangles are the level (glTF, GLB, OBJ, STL, PLY, cooked)",
        ),
        needed(
            "--out",
            "<obj>",
            "where the navigation polygons are written, as OBJ",
        ),
        valued("--cell-size", "<m>", "voxel width in metres (default 0.25)"),
        valued(
            "--cell-height",
            "<m>",
            "voxel height in metres (default 0.125)",
        ),
        valued(
            "--agent-radius",
            "<m>",
            "agent radius in metres (default 0.4)",
        ),
        valued(
            "--agent-height",
            "<m>",
            "agent height in metres (default 2)",
        ),
        valued(
            "--max-climb",
            "<m>",
            "highest step an agent climbs, metres (default 0.4)",
        ),
        valued(
            "--max-slope",
            "<deg>",
            "steepest walkable slope, degrees (default 45)",
        ),
    ],
};

static ASSET_INFO: Spec = Spec {
    positional: None,
    flags: &[needed("--from", "<file>", "the file to identify")],
};

static IMAGE_INFO: Spec = Spec {
    positional: None,
    flags: &[needed("--from", "<file>", "the image or texture file")],
};

static AUDIO_INFO: Spec = Spec {
    positional: None,
    flags: &[needed("--from", "<file>", "the WAV file")],
};

/// Parse the rest of a table-parsed subcommand's line.
///
/// `json` carries a `--json` seen before the subcommand name; `--json`
/// is also accepted anywhere after it, and `help` anywhere asks for the
/// usage text, as it does on every other subcommand.
fn parse_spec(
    command: Command,
    spec: &Spec,
    mut json: bool,
    rest: &mut core::slice::Iter<'_, String>,
) -> Result<Parsed, ParseError> {
    let mut options = Options::default();
    while let Some(argument) = rest.next() {
        let text = argument.as_str();
        match text {
            "--json" => {
                json = true;
                continue;
            }
            "help" | "--help" | "-h" => return Ok(Parsed::Help { json }),
            _ => {}
        }
        if let Some(flag) = spec.flags.iter().find(|flag| flag.flag == text) {
            match flag.value {
                Some(_) => {
                    let value = rest.next().ok_or(ParseError::MissingValue(flag.flag))?;
                    if !flag.repeatable && options.value(flag.flag).is_some() {
                        return Err(ParseError::UnexpectedArgument(format!(
                            "{} given twice",
                            flag.flag
                        )));
                    }
                    options.values.push((flag.flag.to_string(), value.clone()));
                }
                None => {
                    if !options.switch(flag.flag) {
                        options.switches.push(flag.flag.to_string());
                    }
                }
            }
            continue;
        }
        if text.starts_with('-') && text.len() > 1 {
            return Err(ParseError::UnexpectedArgument(text.to_string()));
        }
        match spec.positional {
            Some(_) if options.positional.is_none() => options.positional = Some(text.to_string()),
            _ => return Err(ParseError::UnexpectedArgument(text.to_string())),
        }
    }
    if let Some((placeholder, true)) = spec.positional
        && options.positional.is_none()
    {
        return Err(ParseError::MissingOption {
            command: command.name(),
            option: placeholder,
        });
    }
    for flag in spec.flags {
        if flag.required && options.value(flag.flag).is_none() {
            return Err(ParseError::MissingOption {
                command: command.name(),
                option: required_text(flag),
            });
        }
    }
    Ok(Parsed::Run(Invocation {
        json,
        options,
        ..Invocation::bare(command)
    }))
}

/// A required flag as a missing-option message names it, placeholder
/// included. Every required flag is listed here once, so the text is a
/// `'static` literal rather than an allocation per error.
fn required_text(flag: &FlagSpec) -> &'static str {
    match flag.flag {
        "--from" => "--from <path>",
        "--out" => "--out <path>",
        _ => flag.flag,
    }
}

impl Invocation {
    /// An invocation of `command` with nothing else set.
    #[must_use]
    pub fn bare(command: Command) -> Self {
        Self {
            command,
            json: false,
            smoke: false,
            report: None,
            sample: None,
            sample_args: Vec::new(),
            trace: None,
            pack: None,
            from: None,
            out: None,
            images: None,
            verify: false,
            compare: Vec::new(),
            emit: None,
            target: None,
            features: Vec::new(),
            all_features: false,
            codec: None,
            cooked: false,
            options: Options::default(),
        }
    }
}

/// What parsing decided: run a subcommand, or show usage on request.
/// Help carries the `--json` flag so usage can honor the output contract.
///
/// **The size gap between the variants is deliberate, not overlooked.**
/// `Run` carries the whole parsed command line and `Help` carries one
/// bool, which is what the lint is for — an enum whose small variant is
/// common wastes the difference on every value. Exactly one `Parsed`
/// exists per process: it is built by `parse`, matched immediately, and
/// dropped. Boxing would trade a pointer chase and an allocation for
/// bytes that are never multiplied by anything, and would put a `Box::new`
/// in front of every construction in the tests, where the shape of the
/// value is the thing being read.
#[expect(
    clippy::large_enum_variant,
    reason = "one value per process, built and matched at once; boxing would cost more than the gap"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Invocation),
    Help { json: bool },
}

/// Why parsing failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    NoCommand,
    UnknownCommand(String),
    UnexpectedArgument(String),
    /// An option that takes a value was given without one.
    MissingValue(&'static str),
    /// A subcommand was given without an option it requires.
    MissingOption {
        command: &'static str,
        option: &'static str,
    },
    /// A sample-taking subcommand was given without naming a sample.
    /// Carries the subcommand, so the message names what the caller
    /// typed rather than the first subcommand that ever needed one.
    MissingSample(&'static str),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommand => write!(f, "no command given"),
            Self::UnknownCommand(name) => write!(f, "unknown command `{name}`"),
            Self::UnexpectedArgument(argument) => {
                write!(f, "unexpected argument `{argument}`")
            }
            Self::MissingValue(option) => write!(f, "`{option}` needs a value"),
            // The option text is whole, placeholder included: appending
            // one here read as `--emit <path> or --compare <path>...
            // <path>` for the one case whose option is not a bare flag.
            Self::MissingOption { command, option } => {
                write!(f, "`{command}` needs `{option}`")
            }
            Self::MissingSample(command) => {
                write!(f, "`{command}` needs a sample to run")
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Parse command-line arguments (excluding the program name).
///
/// Everything after `run <sample>` — or `record`'s or `replay`'s — is
/// the sample's own command line and is taken verbatim, so a flag this
/// binary also understands still reaches the sample. Flags meant for
/// `renew` itself therefore go *before* the sample name; putting
/// `--output` after it would forward the flag and produce an error
/// naming something the caller never typed. A single `--` may stand
/// between the two
/// halves for readers; it is the marker, not an argument, so only the
/// first one is dropped and a sample that wants a literal `--` gets it
/// by writing two.
///
/// # Errors
///
/// Returns a [`ParseError`] when no subcommand is given, the subcommand is
/// unknown, or an argument other than the known flags is present —
/// including `--smoke` with any subcommand other than `bench`, `--report`
/// with any subcommand other than `coverage`, `--report` without a path,
/// `coverage` without `--report`, a trace flag given to a subcommand that
/// does not answer to it (including `record --input` and `replay
/// --output`, each of which names the other's flag), `record` or `replay`
/// without one, and any sample-taking subcommand without a sample.
// The scanner is one long match over flag literals, and it is long
// because the flag set is. Splitting it would put half the flags in one
// place and half in another with nothing to say which half a new one
// belongs to — the linter's line count is measuring the size of the
// command line, not a structure problem, so the allowance is taken here
// with the reason rather than by raising the cap for the whole crate.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per flag; splitting the match would scatter the flag set"
)]
pub fn parse(arguments: &[String]) -> Result<Parsed, ParseError> {
    let mut command = None;
    let mut json = false;
    let mut smoke = false;
    let mut help = false;
    let mut report = None;
    let mut trace: Option<(&'static str, String)> = None;
    let mut pack: Option<String> = None;
    let mut from: Option<String> = None;
    let mut out: Option<String> = None;
    let mut images: Option<String> = None;
    let mut verify = false;
    let mut compare: Vec<String> = Vec::new();
    let mut features: Vec<String> = Vec::new();
    let mut all_features = false;
    let mut emit: Option<String> = None;
    let mut target: Option<String> = None;
    let mut codec: Option<String> = None;
    let mut cooked = false;
    let mut sample: Option<String> = None;
    let mut sample_args: Vec<String> = Vec::new();
    // The separator, if it comes at all, comes immediately after the
    // sample name. Tracked rather than inferred from an empty tail, so
    // that a second `--` is an argument even when the first was consumed.
    let mut separator_due = false;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        // Past the sample name nothing is this binary's business, so this
        // arm comes before every flag the binary knows.
        if sample.is_some() {
            let was_due = separator_due;
            separator_due = false;
            if was_due && argument == "--" {
                continue;
            }
            sample_args.push(argument.clone());
            continue;
        }
        match argument.as_str() {
            "--json" => json = true,
            "--smoke" => smoke = true,
            // Consumes its value even under `help`, so the path can never
            // be mistaken for a subcommand.
            "--report" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--report"))?;
                report = Some(path.clone());
            }
            // Same reason as `--report`: the value is consumed here so a
            // path can never be mistaken for a subcommand or a sample.
            "--output" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--output"))?;
                trace = Some(("--output", path.clone()));
            }
            "--input" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--input"))?;
                trace = Some(("--input", path.clone()));
            }
            // The first repeatable value flag in this parser. Repeating
            // accumulates rather than overwriting, because the number of
            // reports IS the thing the comparison checks — a flag that
            // silently kept the last one would turn three targets into
            // one and report agreement.
            "--compare" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--compare"))?;
                compare.push(path.clone());
            }
            // Repeatable for the same reason `--compare` is, and passed
            // to cargo verbatim: cargo already unions repeated
            // occurrences and already accepts comma- or space-separated
            // lists inside one, so splitting or joining here would be
            // this tool inventing a second grammar for a syntax that
            // already has one.
            "--features" => {
                let names = rest.next().ok_or(ParseError::MissingValue("--features"))?;
                features.push(names.clone());
            }
            "--all-features" => all_features = true,
            // Its own flag rather than `--output`, which belongs to
            // `record` and means "write the input you saw here". This
            // writes a target's digests, and a reader who had to know the
            // subcommand to know what a flag meant would be right to
            // complain.
            "--emit" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--emit"))?;
                emit = Some(path.clone());
            }
            // Passed through to every pinned run's cargo invocation, so
            // one code path produces every leg: what differs between a
            // desktop leg and a device one is where the binaries run,
            // not how they are measured.
            "--target" => {
                let triple = rest.next().ok_or(ParseError::MissingValue("--target"))?;
                target = Some(triple.clone());
            }
            // Same reason as `--report`: the value is consumed here so a
            // path can never be mistaken for a subcommand.
            "--pack" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--pack"))?;
                pack = Some(path.clone());
            }
            "--out" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--out"))?;
                out = Some(path.clone());
            }
            "--images" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--images"))?;
                images = Some(path.clone());
            }
            "--from" => {
                let path = rest.next().ok_or(ParseError::MissingValue("--from"))?;
                from = Some(path.clone());
            }
            "--verify" => verify = true,
            "--codec" => {
                let name = rest.next().ok_or(ParseError::MissingValue("--codec"))?;
                codec = Some(name.clone());
            }
            "--cooked" => cooked = true,
            "help" | "--help" | "-h" => help = true,
            other => {
                if help {
                    // Help short-circuits; ignore anything after it.
                    continue;
                }
                if command.is_some_and(Command::takes_sample) {
                    // The first free argument names the sample; the rest
                    // of the line is the sample's, taken above.
                    sample = Some(other.to_string());
                    separator_due = true;
                    continue;
                }
                if command.is_some() {
                    return Err(ParseError::UnexpectedArgument(other.to_string()));
                }
                match Command::from_name(other) {
                    Some(found) => {
                        if let Some(spec) = found.spec() {
                            // The table-parsed subcommands own every
                            // flag after their name; one typed before it
                            // belongs to the scanner's vocabulary and is
                            // not theirs.
                            if let Some(stray) = scanned_flag(
                                smoke,
                                report.is_some(),
                                trace.as_ref().map(|(flag, _)| *flag),
                                &[
                                    ("--pack", pack.is_some()),
                                    ("--from", from.is_some()),
                                    ("--out", out.is_some()),
                                    ("--images", images.is_some()),
                                    ("--verify", verify),
                                    ("--compare", !compare.is_empty()),
                                    ("--features", !features.is_empty()),
                                    ("--all-features", all_features),
                                    ("--emit", emit.is_some()),
                                    ("--target", target.is_some()),
                                    ("--codec", codec.is_some()),
                                    ("--cooked", cooked),
                                ],
                            ) {
                                return Err(ParseError::UnexpectedArgument(stray.to_string()));
                            }
                            return parse_spec(found, spec, json, &mut rest);
                        }
                        command = Some(found);
                    }
                    None => return Err(ParseError::UnknownCommand(other.to_string())),
                }
            }
        }
    }
    if help {
        return Ok(Parsed::Help { json });
    }
    check_determinism_ownership(command, emit.as_deref(), &compare, target.as_deref())?;
    check_combination(
        command,
        smoke,
        report.as_deref(),
        trace.as_ref().map(|(flag, _)| *flag),
        sample.as_deref(),
        &features,
        all_features,
    )?;
    check_file_combination(
        command,
        pack.as_deref(),
        from.as_deref(),
        out.as_deref(),
        images.as_deref(),
        verify,
    )?;
    check_determinism_mode(command, emit.as_deref(), &compare, target.as_deref())?;
    // `--codec` and `--cooked` each belong to one subcommand.
    if codec.is_some() && command != Some(Command::AssetPack) {
        return Err(ParseError::UnexpectedArgument("--codec".to_string()));
    }
    if let Some(name) = codec.as_deref()
        && !matches!(name, "none" | "rle" | "lz4")
    {
        return Err(ParseError::UnexpectedArgument(format!(
            "--codec {name}: the codecs are none, rle and lz4"
        )));
    }
    if cooked && command != Some(Command::AssetImport) {
        return Err(ParseError::UnexpectedArgument("--cooked".to_string()));
    }

    match command {
        Some(command) => Ok(Parsed::Run(Invocation {
            command,
            json,
            smoke,
            report,
            sample,
            sample_args,
            trace: trace.map(|(_, path)| path),
            pack,
            from,
            out,
            images,
            verify,
            compare,
            emit,
            target,
            features,
            all_features,
            codec,
            cooked,
            options: Options::default(),
        })),
        None => Err(ParseError::NoCommand),
    }
}

/// The first scanner-owned flag that was typed, if any: what a
/// table-parsed subcommand refuses when it appears before its name.
fn scanned_flag(
    smoke: bool,
    report: bool,
    trace: Option<&'static str>,
    others: &[(&'static str, bool)],
) -> Option<&'static str> {
    if smoke {
        return Some("--smoke");
    }
    if report {
        return Some("--report");
    }
    if let Some(flag) = trace {
        return Some(flag);
    }
    others
        .iter()
        .find(|(_, given)| *given)
        .map(|(flag, _)| *flag)
}

/// `--emit`, `--compare` and `--target` belong to `determinism` and
/// nothing else.
///
/// Separate from [`check_combination`] for the reason its neighbour
/// already records: that function carries five parameters and reads as a
/// list of rules only while it does.
fn check_determinism_ownership(
    command: Option<Command>,
    emit: Option<&str>,
    compare: &[String],
    target: Option<&str>,
) -> Result<(), ParseError> {
    if command == Some(Command::Determinism) {
        return Ok(());
    }
    if emit.is_some() {
        return Err(ParseError::UnexpectedArgument("--emit".to_string()));
    }
    if !compare.is_empty() {
        return Err(ParseError::UnexpectedArgument("--compare".to_string()));
    }
    // `build --target` reads like cargo's flag of the same name and is
    // not one: nothing outside this subcommand passes it anywhere. Left
    // accepted, it would be a flag that looks like it cross-compiled.
    if target.is_some() {
        return Err(ParseError::UnexpectedArgument("--target".to_string()));
    }
    Ok(())
}

/// The determinism subcommand's requirement: exactly one mode.
///
/// Split from [`check_determinism_ownership`] and called after every
/// other ownership rule, because this module's ordering convention is
/// that "this flag is not yours" always precedes "you are missing one".
/// Together in one function, `determinism --smoke` reported the missing
/// mode instead of the stray flag, and `run --emit x` reported a missing
/// sample instead of a flag that is not `run`'s.
fn check_determinism_mode(
    command: Option<Command>,
    emit: Option<&str>,
    compare: &[String],
    target: Option<&str>,
) -> Result<(), ParseError> {
    if command != Some(Command::Determinism) {
        return Ok(());
    }
    // `--target` selects what to build and run; `--compare` builds and
    // runs nothing, reading reports that already exist and already say
    // where they ran. Accepting the pair silently is how somebody comes
    // to believe a comparison covered a target it never saw.
    if target.is_some() && !compare.is_empty() {
        return Err(ParseError::UnexpectedArgument(
            "--target with --compare: a comparison reads legs that already ran, and each \
             one names its own platform"
                .to_string(),
        ));
    }
    // Neither is a subcommand asked to do nothing; both is a subcommand
    // asked to do two things, and choosing one silently is how a lane
    // emits when it meant to compare.
    if emit.is_some() && !compare.is_empty() {
        return Err(ParseError::UnexpectedArgument(
            "--emit with --compare: one run either reports a target or holds several \
             against each other"
                .to_string(),
        ));
    }
    if emit.is_none() && compare.is_empty() {
        return Err(ParseError::MissingOption {
            command: "determinism",
            option: "--emit <path> or --compare <path>...",
        });
    }
    Ok(())
}

/// The asset subcommands' own flag rules.
///
/// Separate from [`check_combination`] rather than more parameters on
/// it: that function already carries five, and the four file flags
/// here would make the one thing it is good at — reading as a list of
/// rules — stop being true.
fn check_file_combination(
    command: Option<Command>,
    pack: Option<&str>,
    from: Option<&str>,
    out: Option<&str>,
    images: Option<&str>,
    verify: bool,
) -> Result<(), ParseError> {
    let is_pack = command == Some(Command::AssetPack);
    let is_inspect = command == Some(Command::AssetInspect);
    let is_compile = command == Some(Command::UiCompile);
    let is_import = command == Some(Command::AssetImport);

    // Stray flags first, matching the order the other rules use: a flag
    // on the wrong subcommand is as unexpected as any other argument.
    if pack.is_some() && !(is_pack || is_inspect) {
        return Err(ParseError::UnexpectedArgument("--pack".to_string()));
    }
    if from.is_some() && !(is_pack || is_compile || is_import) {
        return Err(ParseError::UnexpectedArgument("--from".to_string()));
    }
    if out.is_some() && !(is_compile || is_import) {
        return Err(ParseError::UnexpectedArgument("--out".to_string()));
    }
    if verify && !is_inspect {
        return Err(ParseError::UnexpectedArgument("--verify".to_string()));
    }
    if images.is_some() && !is_import {
        return Err(ParseError::UnexpectedArgument("--images".to_string()));
    }
    // **An empty path is the working directory**, and `create_dir_all("")`
    // succeeds, so `--images ""` would quietly scatter a model's textures
    // wherever the process happens to be standing. Refused where the
    // other path rules live rather than deep in the writer.
    if images.is_some_and(str::is_empty) {
        return Err(ParseError::MissingValue("--images"));
    }

    // Then what each subcommand cannot work without. Both paths are the
    // whole input: guessing one would be worse than refusing.
    if (is_pack || is_inspect) && pack.is_none() {
        return Err(ParseError::MissingOption {
            command: if is_pack {
                "asset-pack"
            } else {
                "asset-inspect"
            },
            option: "--pack <path>",
        });
    }
    if is_pack && from.is_none() {
        return Err(ParseError::MissingOption {
            command: "asset-pack",
            option: "--from <path>",
        });
    }
    if is_compile && from.is_none() {
        return Err(ParseError::MissingOption {
            command: "ui-compile",
            option: "--from <path>",
        });
    }
    if is_compile && out.is_none() {
        return Err(ParseError::MissingOption {
            command: "ui-compile",
            option: "--out <path>",
        });
    }
    // Both paths are the whole input here too. There is no default
    // output name derived from the input: a tool that invents a path is
    // a tool that can overwrite a file the caller did not name.
    if is_import && from.is_none() {
        return Err(ParseError::MissingOption {
            command: "asset-import",
            option: "--from <path>",
        });
    }
    if is_import && out.is_none() {
        return Err(ParseError::MissingOption {
            command: "asset-import",
            option: "--out <path>",
        });
    }
    Ok(())
}

/// The rules that can only be decided once the whole line has been read:
/// which subcommand a flag belongs to, and which subcommands require one.
///
/// Split out of [`parse`] so the scan and the cross-argument rules can
/// each be read on their own — the scan says what was typed, this says
/// whether the combination means anything.
///
/// Order matters and is deliberate. Every "this flag is not yours" rule
/// comes before every "you are missing a flag" rule, so a caller who
/// typed a flag hears about the flag they typed rather than about a
/// different one they did not. `coverage --smoke` set that precedent.
fn check_combination(
    command: Option<Command>,
    smoke: bool,
    report: Option<&str>,
    trace: Option<&'static str>,
    sample: Option<&str>,
    features: &[String],
    all_features: bool,
) -> Result<(), ParseError> {
    // Features belong to the subcommands that hand them to cargo: the
    // sample-takers, where they name a sample's optional capabilities,
    // and the workspace verbs, where they mean exactly what cargo means
    // and the envelope's `coverage` field repeats what was enabled. This
    // rule once refused the workspace verbs because a feature there "would
    // have to mean something this tool has not decided" — the coverage
    // statement is that decision, made.
    let takes_features =
        command.is_some_and(|named| named.takes_sample() || named.takes_workspace_features());
    if !features.is_empty() && !takes_features {
        return Err(ParseError::UnexpectedArgument("--features".to_string()));
    }
    // The everything switch is for the workspace verbs alone: a sample
    // names its features because starting it *is* choosing a shape, where
    // a verifier asking for the widest build is asking a workspace-wide
    // question.
    if all_features && !command.is_some_and(Command::takes_workspace_features) {
        return Err(ParseError::UnexpectedArgument("--all-features".to_string()));
    }
    if smoke && command != Some(Command::Bench) {
        // The flag belongs to exactly one subcommand; anywhere else it is
        // as unexpected as any stray argument.
        return Err(ParseError::UnexpectedArgument("--smoke".to_string()));
    }
    if report.is_some() && command != Some(Command::Coverage) {
        return Err(ParseError::UnexpectedArgument("--report".to_string()));
    }
    // A trace flag the subcommand does not answer to, which covers three
    // cases at once: any subcommand that takes neither, no subcommand at
    // all, and each of record and replay handed the other's flag —
    // `record --input` names a real flag, but reading it as `--output`
    // would write over the file the caller meant to read.
    if let Some(given) = trace {
        let answers_to = command.and_then(Command::trace_flags);
        if answers_to.map(|(flag, _)| flag) != Some(given) {
            return Err(ParseError::UnexpectedArgument(given.to_string()));
        }
    }
    if command == Some(Command::Coverage) && report.is_none() {
        // The report is the whole input: coverage has nothing to read
        // without it, and guessing a path would be worse than refusing.
        return Err(ParseError::MissingOption {
            command: "coverage",
            option: "--report <path>",
        });
    }
    // The path is the whole input for these two, exactly as `--report`
    // is for coverage: there is nothing to record to, or replay from.
    if let Some(named) = command
        && let Some(expected) = named.trace_flag_text()
        && trace.is_none()
    {
        return Err(ParseError::MissingOption {
            command: named.name(),
            option: expected,
        });
    }
    if let Some(named) = command
        && named.takes_sample()
        && sample.is_none()
    {
        // Guessing a sample would be worse than refusing: which one runs
        // is the entire content of the command.
        return Err(ParseError::MissingSample(named.name()));
    }
    Ok(())
}

/// The usage text printed for `help` and for usage errors.
#[must_use]
pub fn usage() -> String {
    use core::fmt::Write as _;

    let mut text = String::from(concat!(
        "usage: renew <command> [options]\n",
        "       renew [options] run <sample> [--] [sample arguments...]\n",
        "       renew record --output <path> <sample> [--] [sample arguments...]\n",
        "       renew replay --input <path> <sample> [--] [sample arguments...]\n",
        "\ncommands:\n",
    ));
    for command in Command::ALL {
        let name = command.name();
        let summary = command.summary();
        let _ = writeln!(text, "  {name:<9}  {summary}");
    }
    text.push_str("\nproject and asset commands (their flags follow the command name):\n");
    for command in Command::ALL {
        let Some(spec) = command.spec() else {
            continue;
        };
        let name = command.name();
        let _ = write!(text, "  renew {name}");
        if let Some((placeholder, _)) = spec.positional {
            let _ = write!(text, " {placeholder}");
        }
        text.push('\n');
        for flag in spec.flags {
            let shape = match flag.value {
                Some(value) => format!("{} {value}", flag.flag),
                None => flag.flag.to_string(),
            };
            let required = if flag.required { " (required)" } else { "" };
            let _ = writeln!(text, "      {shape:<28} {}{required}", flag.help);
        }
    }
    text.push_str(concat!(
        "\noptions:\n",
        "  --json            emit one machine-readable JSON document on stdout\n",
        "  --report <path>   (coverage only, required) the llvm-cov JSON export to read\n",
        "  --smoke           (bench only) run each benchmark once, without statistics\n",
        "  --output <path>   (record only, required) the trace file to write\n",
        "  --input <path>    (replay only, required) the trace file to read\n",
        "  --pack <path>     (asset-pack, asset-inspect; required) the pack file\n",
        "  --from <path>     (asset-pack, ui-compile, asset-import; required) the\n",
        "                    directory to pack, the text document to compile, or\n",
        "                    the model file to read\n",
        "  --out <path>      (ui-compile, asset-import; required) where the\n",
        "                    compiled document, or the canonical mesh, is written\n",
        "  --images <path>   (asset-import only) write the model's own images into\n",
        "                    this directory; without it they are counted, not written\n",
        "  --verify          (asset-inspect only) check each entry against its digest\n",
        "  --emit <path>     (determinism only) write this target's digests here\n",
        "  --compare <path>  (determinism only, repeatable) a target report to compare\n",
        "  --target <triple> (determinism --emit only) build and run the pinned\n",
        "                    simulations for this triple, through cargo's runner\n",
        "                    mechanism where one is configured\n",
        "  --features <list> (run, record, replay, build, test, bench, lint;\n",
        "                    repeatable) cargo features, e.g. `--features window` for\n",
        "                    a window; the envelope's `coverage` field repeats what\n",
        "                    was enabled\n",
        "  --all-features    (build, test, bench, lint) enable every feature of every\n",
        "                    member -- the coverage-complete build a verifier asks for\n",
        "  --codec <name>    (asset-pack only) write the indexed pack format with this\n",
        "                    codec: none, rle or lz4 (what the app's pack mount reads)\n",
        "  --cooked          (asset-import only) write the cooked model, keeping\n",
        "                    materials, nodes, skins and clips, instead of the mesh blob\n",
        "  --help, -h        print this text; `renew help` does the same\n",
        "\nEverything after `run <sample>` goes to the sample untouched, including\n",
        "flags renew itself knows: `renew run hello_triangle --json` gives the sample\n",
        "`--json`, while `renew --json run hello_triangle` gives it to renew. One `--`\n",
        "after the sample name is an optional separator and is not passed on.\n",
        "\n`record` and `replay` are `run` with a trace file: their flag goes before\n",
        "the sample name for the same reason, and reaches the sample as\n",
        "`--record-trace <path>` or `--replay-trace <path>` at the front of its line.\n",
        "Recording and replaying are headless: a windowed replay is a live run\n",
        "wearing a replay's name. How a sample spells headless is the sample's own\n",
        "business — some take `--headless`, others are headless unless asked for a\n",
        "window — so its usage says which, and this tool assumes nothing.\n",
        "\n`--features` reaches cargo, not the sample. It builds the sample with those\n",
        "features on, which is how a sample's optional capabilities are named:\n",
        "`renew --features window run glide --window` builds the window in, then\n",
        "asks for it.\n",
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    /// The invocation a bare subcommand parses to.
    fn plain(command: Command) -> Invocation {
        Invocation::bare(command)
    }

    /// The shortest line a table-parsed subcommand accepts, and what it
    /// parses to: the required positional and required flags, each with a
    /// placeholder value.
    fn minimal_spec_line(command: Command, spec: &Spec) -> (Vec<&'static str>, Invocation) {
        let mut line = vec![command.name()];
        let mut options = Options::default();
        if let Some((_, true)) = spec.positional {
            line.push("thing");
            options.positional = Some("thing".to_string());
        }
        for flag in spec.flags.iter().filter(|flag| flag.required) {
            line.extend([flag.flag, "value"]);
            options
                .values
                .push((flag.flag.to_string(), "value".to_string()));
        }
        (
            line,
            Invocation {
                options,
                ..plain(command)
            },
        )
    }

    #[test]
    fn table_parsed_flags_follow_the_name_and_are_checked() {
        assert_eq!(
            parse(&arguments(&[
                "--json",
                "new",
                "game",
                "--template",
                "2d",
                "--path",
                "games"
            ])),
            Ok(Parsed::Run(Invocation {
                json: true,
                options: Options {
                    positional: Some("game".to_string()),
                    values: vec![
                        ("--template".to_string(), "2d".to_string()),
                        ("--path".to_string(), "games".to_string()),
                    ],
                    switches: Vec::new(),
                },
                ..plain(Command::New)
            }))
        );
        assert_eq!(
            parse(&arguments(&["new"])),
            Err(ParseError::MissingOption {
                command: "new",
                option: "<name>",
            })
        );
        assert_eq!(
            parse(&arguments(&["texture", "--from", "a.png"])),
            Err(ParseError::MissingOption {
                command: "texture",
                option: "--out <path>",
            })
        );
        assert_eq!(
            parse(&arguments(&[
                "texture", "--mips", "--from", "a.png", "--out", "a.dds", "--mips"
            ])),
            Ok(Parsed::Run(Invocation {
                options: Options {
                    positional: None,
                    values: vec![
                        ("--from".to_string(), "a.png".to_string()),
                        ("--out".to_string(), "a.dds".to_string()),
                    ],
                    switches: vec!["--mips".to_string()],
                },
                ..plain(Command::Texture)
            }))
        );
        // Repeatable flags accumulate; others refuse a second value.
        let parsed = parse(&arguments(&[
            "headless",
            "--features",
            "a",
            "--features",
            "b",
        ]));
        assert!(
            matches!(&parsed, Ok(Parsed::Run(inv)) if inv.options.values_of("--features").count() == 2),
            "{parsed:?}"
        );
        assert!(matches!(
            parse(&arguments(&["shot", "--out", "a.png", "--out", "b.png"])),
            Err(ParseError::UnexpectedArgument(_))
        ));
        // A scanner flag before a table-parsed name is not that command's.
        assert_eq!(
            parse(&arguments(&["--from", "x", "texture", "--out", "y"])),
            Err(ParseError::UnexpectedArgument("--from".to_string()))
        );
        assert_eq!(
            parse(&arguments(&["doc", "renew-app", "extra"])),
            Err(ParseError::UnexpectedArgument("extra".to_string()))
        );
        assert_eq!(
            parse(&arguments(&["new", "--help"])),
            Ok(Parsed::Help { json: false })
        );
    }

    #[test]
    fn codec_and_cooked_belong_to_their_one_subcommand() {
        assert_eq!(
            parse(&arguments(&[
                "asset-pack",
                "--from",
                "d",
                "--pack",
                "p",
                "--codec",
                "lz4"
            ])),
            Ok(Parsed::Run(Invocation {
                from: Some("d".to_string()),
                pack: Some("p".to_string()),
                codec: Some("lz4".to_string()),
                ..plain(Command::AssetPack)
            }))
        );
        assert!(matches!(
            parse(&arguments(&[
                "asset-pack",
                "--from",
                "d",
                "--pack",
                "p",
                "--codec",
                "zip"
            ])),
            Err(ParseError::UnexpectedArgument(_))
        ));
        assert_eq!(
            parse(&arguments(&[
                "asset-inspect",
                "--pack",
                "p",
                "--codec",
                "lz4"
            ])),
            Err(ParseError::UnexpectedArgument("--codec".to_string()))
        );
        assert_eq!(
            parse(&arguments(&[
                "asset-pack",
                "--from",
                "d",
                "--pack",
                "p",
                "--cooked"
            ])),
            Err(ParseError::UnexpectedArgument("--cooked".to_string()))
        );
    }

    /// Every subcommand except the one a flag belongs to. Derived from
    /// `Command::ALL` rather than written out, so a subcommand added
    /// later cannot quietly escape the rejection tests below.
    fn all_except(owner: Command) -> impl Iterator<Item = Command> {
        Command::ALL.into_iter().filter(move |c| *c != owner)
    }

    /// What `run <sample>` with a given tail must parse to.
    fn running(sample: &str, sample_args: &[&str]) -> Parsed {
        Parsed::Run(Invocation {
            sample: Some(sample.to_string()),
            sample_args: sample_args.iter().map(ToString::to_string).collect(),
            ..plain(Command::Run)
        })
    }

    #[test]
    fn every_command_parses_by_name() {
        for command in Command::ALL {
            let name = command.name();
            // Four subcommands need more than their name: coverage takes
            // a required option, run takes the sample, and record and
            // replay take both. All still have to round-trip by name.
            let (line, expected) = match command {
                Command::Coverage => (
                    vec![name, "--report", "cov.json"],
                    Invocation {
                        report: Some("cov.json".to_string()),
                        ..plain(command)
                    },
                ),
                Command::AssetPack => (
                    vec![name, "--from", "assets", "--pack", "out.rpk"],
                    Invocation {
                        from: Some("assets".to_string()),
                        pack: Some("out.rpk".to_string()),
                        ..plain(command)
                    },
                ),
                Command::AssetImport => (
                    vec![name, "--from", "model.obj", "--out", "model.msh"],
                    Invocation {
                        from: Some("model.obj".to_string()),
                        out: Some("model.msh".to_string()),
                        ..plain(command)
                    },
                ),
                Command::UiCompile => (
                    vec![name, "--from", "menu.ui", "--out", "menu.uib"],
                    Invocation {
                        from: Some("menu.ui".to_string()),
                        out: Some("menu.uib".to_string()),
                        ..plain(command)
                    },
                ),
                Command::AssetInspect => (
                    vec![name, "--pack", "out.rpk"],
                    Invocation {
                        pack: Some("out.rpk".to_string()),
                        ..plain(command)
                    },
                ),
                Command::Run => (
                    vec![name, "hello_triangle"],
                    Invocation {
                        sample: Some("hello_triangle".to_string()),
                        ..plain(command)
                    },
                ),
                // Emit rather than compare: both modes are covered by
                // their own tests below, and this one is about the name
                // round-tripping, so it takes the shorter line.
                Command::Determinism => (
                    vec![name, "--emit", "leg.json"],
                    Invocation {
                        emit: Some("leg.json".to_string()),
                        ..plain(command)
                    },
                ),
                Command::Record | Command::Replay => {
                    // Whichever flag this one owns, taken from the same
                    // table the parser consults, so the two cannot drift.
                    let (flag, _) = command
                        .trace_flags()
                        .expect("record and replay carry flags");
                    (
                        vec![name, flag, "walk.trace", "input_echo"],
                        Invocation {
                            sample: Some("input_echo".to_string()),
                            trace: Some("walk.trace".to_string()),
                            ..plain(command)
                        },
                    )
                }
                _ => match command.spec() {
                    Some(spec) => minimal_spec_line(command, spec),
                    None => (vec![name], plain(command)),
                },
            };
            assert_eq!(
                parse(&arguments(&line)),
                Ok(Parsed::Run(expected)),
                "command `{name}` did not round-trip"
            );
        }
    }

    /// **Both paths are required, and neither is invented.**
    ///
    /// A tool that derived an output name from an input name is a tool
    /// that can overwrite a file the caller did not name, so the parser
    /// refuses rather than defaulting — and it says which of the two is
    /// missing, because "usage:" is not an answer to "what did I get
    /// wrong".
    #[test]
    fn asset_import_needs_both_of_its_paths() {
        assert_eq!(
            parse(&arguments(&["asset-import", "--out", "mesh.blob"])),
            Err(ParseError::MissingOption {
                command: "asset-import",
                option: "--from <path>",
            })
        );
        assert_eq!(
            parse(&arguments(&["asset-import", "--from", "model.stl"])),
            Err(ParseError::MissingOption {
                command: "asset-import",
                option: "--out <path>",
            })
        );

        // And with both, it parses to exactly the two paths and nothing
        // else — no default, no derived name.
        assert_eq!(
            parse(&arguments(&[
                "asset-import",
                "--from",
                "model.stl",
                "--out",
                "mesh.blob",
            ])),
            Ok(Parsed::Run(Invocation {
                from: Some("model.stl".to_string()),
                out: Some("mesh.blob".to_string()),
                ..plain(Command::AssetImport)
            }))
        );
    }

    /// The two modes are one subcommand, and parsing is what keeps them
    /// from becoming three: neither is a run asked to do nothing, both is
    /// a run asked to do two things, and choosing one silently is how a
    /// lane emits when it meant to compare.
    #[test]
    fn determinism_takes_exactly_one_mode() {
        assert_eq!(
            parse(&arguments(&["determinism", "--emit", "leg.json"])),
            Ok(Parsed::Run(Invocation {
                emit: Some("leg.json".to_string()),
                ..plain(Command::Determinism)
            }))
        );

        // Repeating accumulates rather than overwrites: how many reports
        // there are IS what the comparison checks, and a flag that kept
        // only the last would turn three targets into one and report
        // agreement.
        assert_eq!(
            parse(&arguments(&[
                "determinism",
                "--compare",
                "a.json",
                "--compare",
                "b.json",
            ])),
            Ok(Parsed::Run(Invocation {
                compare: vec!["a.json".to_string(), "b.json".to_string()],
                ..plain(Command::Determinism)
            }))
        );

        let both = parse(&arguments(&[
            "determinism",
            "--emit",
            "leg.json",
            "--compare",
            "a.json",
        ]));
        assert!(
            matches!(both, Err(ParseError::UnexpectedArgument(_))),
            "{both:?}"
        );

        let neither = parse(&arguments(&["determinism"]));
        assert_eq!(
            neither,
            Err(ParseError::MissingOption {
                command: "determinism",
                option: "--emit <path> or --compare <path>...",
            })
        );
    }

    /// All three flags belong to `determinism` and to nothing else.
    /// Derived from `Command::ALL` like the other ownership tests here,
    /// so a subcommand added later cannot quietly escape the rejection.
    ///
    /// `--target` is the one worth stating twice: it is spelled exactly
    /// like cargo's flag, so `renew build --target aarch64-linux-android`
    /// is a plausible thing to type and nothing in this tool would have
    /// cross-compiled anything.
    #[test]
    fn the_determinism_flags_are_refused_on_every_other_subcommand() {
        for command in all_except(Command::Determinism) {
            for flag in ["--emit", "--compare", "--target"] {
                let line = vec![command.name(), flag, "leg.json"];
                let parsed = parse(&arguments(&line));
                let name = command.name();
                assert!(
                    matches!(&parsed, Err(ParseError::UnexpectedArgument(named)) if named == flag),
                    "`{name} {flag}` should be refused by name, got {parsed:?}"
                );
            }
        }
    }

    /// A flag that takes a path consumes it, so a path can never be read
    /// as a subcommand — and a flag given without one is named rather
    /// than silently ignored.
    #[test]
    fn the_determinism_flags_refuse_a_missing_value() {
        assert_eq!(
            parse(&arguments(&["determinism", "--emit"])),
            Err(ParseError::MissingValue("--emit"))
        );
        assert_eq!(
            parse(&arguments(&["determinism", "--compare"])),
            Err(ParseError::MissingValue("--compare"))
        );
        assert_eq!(
            parse(&arguments(&["determinism", "--target"])),
            Err(ParseError::MissingValue("--target"))
        );
    }

    /// The triple reaches the invocation, and only in the mode that can
    /// act on it.
    ///
    /// `--target` selects what to build and run. `--compare` builds and
    /// runs nothing — it reads reports that already exist, each naming
    /// the platform it ran on. Accepting the pair would leave a flag
    /// that appears to have widened a comparison and did not, which is
    /// the reading that turns an unexercised target into a green lane.
    #[test]
    fn a_target_triple_reaches_emit_and_is_refused_beside_compare() {
        assert_eq!(
            parse(&arguments(&[
                "determinism",
                "--emit",
                "leg.json",
                "--target",
                "x86_64-linux-android",
            ])),
            Ok(Parsed::Run(Invocation {
                emit: Some("leg.json".to_string()),
                target: Some("x86_64-linux-android".to_string()),
                ..plain(Command::Determinism)
            }))
        );

        let with_compare = parse(&arguments(&[
            "determinism",
            "--compare",
            "a.json",
            "--target",
            "x86_64-linux-android",
        ]));
        assert!(
            matches!(&with_compare, Err(ParseError::UnexpectedArgument(said)) if said.contains("--target") && said.contains("--compare")),
            "the refusal should name both flags, got {with_compare:?}"
        );
    }

    #[test]
    fn json_flag_parses_in_either_position() {
        let before = parse(&arguments(&["--json", "build"]));
        let after = parse(&arguments(&["build", "--json"]));
        let expected = Ok(Parsed::Run(Invocation {
            json: true,
            ..plain(Command::Build)
        }));
        assert_eq!(before, expected);
        assert_eq!(after, expected);
    }

    #[test]
    fn smoke_parses_with_bench_in_either_position_and_with_json() {
        let expected = Ok(Parsed::Run(Invocation {
            smoke: true,
            ..plain(Command::Bench)
        }));
        assert_eq!(parse(&arguments(&["bench", "--smoke"])), expected);
        assert_eq!(parse(&arguments(&["--smoke", "bench"])), expected);
        assert_eq!(
            parse(&arguments(&["bench", "--smoke", "--json"])),
            Ok(Parsed::Run(Invocation {
                json: true,
                smoke: true,
                ..plain(Command::Bench)
            }))
        );
    }

    #[test]
    fn smoke_with_any_other_subcommand_is_rejected() {
        for command in all_except(Command::Bench) {
            let name = command.name();
            assert_eq!(
                parse(&arguments(&[name, "--smoke"])),
                Err(ParseError::UnexpectedArgument("--smoke".to_string())),
                "`{name} --smoke` must be rejected"
            );
        }
        assert_eq!(
            parse(&arguments(&["--smoke"])),
            Err(ParseError::UnexpectedArgument("--smoke".to_string()))
        );
    }

    #[test]
    fn report_parses_with_coverage_in_either_position_and_with_json() {
        let expected = Ok(Parsed::Run(Invocation {
            report: Some("target/cov.json".to_string()),
            ..plain(Command::Coverage)
        }));
        assert_eq!(
            parse(&arguments(&["coverage", "--report", "target/cov.json"])),
            expected
        );
        assert_eq!(
            parse(&arguments(&["--report", "target/cov.json", "coverage"])),
            expected
        );
        assert_eq!(
            parse(&arguments(&["coverage", "--report", "cov.json", "--json"])),
            Ok(Parsed::Run(Invocation {
                json: true,
                report: Some("cov.json".to_string()),
                ..plain(Command::Coverage)
            }))
        );
    }

    #[test]
    fn report_with_any_other_subcommand_is_rejected() {
        for command in all_except(Command::Coverage) {
            let name = command.name();
            assert_eq!(
                parse(&arguments(&[name, "--report", "cov.json"])),
                Err(ParseError::UnexpectedArgument("--report".to_string())),
                "`{name} --report` must be rejected"
            );
        }
        assert_eq!(
            parse(&arguments(&["--report", "cov.json"])),
            Err(ParseError::UnexpectedArgument("--report".to_string()))
        );
    }

    #[test]
    fn coverage_without_a_report_is_rejected() {
        assert_eq!(
            parse(&arguments(&["coverage"])),
            Err(ParseError::MissingOption {
                command: "coverage",
                option: "--report <path>",
            })
        );
    }

    #[test]
    fn a_report_flag_without_a_path_is_rejected() {
        assert_eq!(
            parse(&arguments(&["coverage", "--report"])),
            Err(ParseError::MissingValue("--report"))
        );
    }

    #[test]
    fn a_report_path_is_never_read_as_a_subcommand() {
        // `--report` consumes the token after it, so a path that happens to
        // spell a subcommand stays a path.
        assert_eq!(
            parse(&arguments(&["coverage", "--report", "build"])),
            Ok(Parsed::Run(Invocation {
                report: Some("build".to_string()),
                ..plain(Command::Coverage)
            }))
        );
    }

    /// Each of the two owns exactly one flag, and each must refuse the
    /// other's: they differ only in direction, so a swap that parsed
    /// would read the file the caller asked to write.
    #[test]
    fn record_and_replay_take_their_own_flag_and_refuse_the_others() {
        for command in [Command::Record, Command::Replay] {
            let name = command.name();
            let (mine, _) = command.trace_flags().expect("both carry a flag");
            assert_eq!(
                parse(&arguments(&[name, mine, "walk.trace", "input_echo"])),
                Ok(Parsed::Run(Invocation {
                    sample: Some("input_echo".to_string()),
                    trace: Some("walk.trace".to_string()),
                    ..plain(command)
                })),
                "`{name} {mine}` must parse"
            );
            // The flag before the subcommand name, as `--report` allows.
            assert_eq!(
                parse(&arguments(&[mine, "walk.trace", name, "input_echo"])),
                Ok(Parsed::Run(Invocation {
                    sample: Some("input_echo".to_string()),
                    trace: Some("walk.trace".to_string()),
                    ..plain(command)
                })),
                "`{mine} … {name}` must parse"
            );
            let (theirs, _) = all_except(command)
                .find_map(Command::trace_flags)
                .expect("the other subcommand carries the other flag");
            assert_eq!(
                parse(&arguments(&[name, theirs, "walk.trace", "input_echo"])),
                Err(ParseError::UnexpectedArgument(theirs.to_string())),
                "`{name} {theirs}` must be rejected"
            );
        }
    }

    /// The mirror of the `--smoke` and `--report` rejections: a trace
    /// flag anywhere it is not owned, derived from `ALL` so a subcommand
    /// added later cannot escape it.
    #[test]
    fn a_trace_flag_with_any_other_subcommand_is_rejected() {
        for owner in [Command::Record, Command::Replay] {
            let (flag, _) = owner.trace_flags().expect("both carry a flag");
            for command in all_except(owner) {
                let name = command.name();
                assert_eq!(
                    parse(&arguments(&[name, flag, "walk.trace"])),
                    Err(ParseError::UnexpectedArgument(flag.to_string())),
                    "`{name} {flag}` must be rejected"
                );
            }
            // And with no subcommand at all, rather than `NoCommand`.
            assert_eq!(
                parse(&arguments(&[flag, "walk.trace"])),
                Err(ParseError::UnexpectedArgument(flag.to_string()))
            );
        }
    }

    /// `--out` anywhere ui-compile is not: within the file-flag rules
    /// strays answer before missing flags, so even asset-pack hears
    /// about the `--out` it typed rather than the `--pack` it did not.
    /// Sample-taking subcommands answer from their own earlier rules
    /// first, which is why they are not looped here.
    #[test]
    fn the_out_flag_on_another_subcommand_is_rejected() {
        for command in [
            Command::Check,
            Command::Modules,
            Command::Lint,
            Command::AssetPack,
        ] {
            let name = command.name();
            assert_eq!(
                parse(&arguments(&[name, "--out", "menu.uib"])),
                Err(ParseError::UnexpectedArgument("--out".to_string())),
                "`{name} --out` must be rejected"
            );
        }
    }

    /// ui-compile without either of its two paths names the one that
    /// is missing — input first, matching the rule order.
    #[test]
    fn ui_compile_without_its_paths_is_rejected() {
        assert_eq!(
            parse(&arguments(&["ui-compile", "--out", "menu.uib"])),
            Err(ParseError::MissingOption {
                command: "ui-compile",
                option: "--from <path>",
            })
        );
        assert_eq!(
            parse(&arguments(&["ui-compile", "--from", "menu.ui"])),
            Err(ParseError::MissingOption {
                command: "ui-compile",
                option: "--out <path>",
            })
        );
    }

    #[test]
    fn a_trace_subcommand_without_its_flag_is_rejected() {
        for command in [Command::Record, Command::Replay] {
            let name = command.name();
            // The reported text, which carries the flag's placeholder —
            // the message renders the option whole and appends nothing.
            let flag = command.trace_flag_text().expect("both carry a flag");
            assert_eq!(
                parse(&arguments(&[name, "input_echo"])),
                Err(ParseError::MissingOption {
                    command: name,
                    option: flag,
                }),
                "`{name}` without {flag} must be rejected"
            );
        }
    }

    #[test]
    fn a_trace_flag_without_a_path_is_rejected() {
        for command in [Command::Record, Command::Replay] {
            let (flag, _) = command.trace_flags().expect("both carry a flag");
            assert_eq!(
                parse(&arguments(&[command.name(), flag])),
                Err(ParseError::MissingValue(flag))
            );
        }
    }

    /// The ordering rule these subcommands exist to respect: past the
    /// sample name, a flag `renew` knows is the sample's. Written out
    /// because it is the failure the design named — `--output` after the
    /// sample would be forwarded, and the sample would reject a flag the
    /// caller did type, blaming the wrong tool.
    #[test]
    fn a_trace_flag_after_the_sample_name_belongs_to_the_sample() {
        assert_eq!(
            parse(&arguments(&[
                "record",
                "--output",
                "a.trace",
                "input_echo",
                "--output",
                "b.trace",
            ])),
            Ok(Parsed::Run(Invocation {
                sample: Some("input_echo".to_string()),
                sample_args: vec!["--output".to_string(), "b.trace".to_string()],
                trace: Some("a.trace".to_string()),
                ..plain(Command::Record)
            }))
        );
    }

    #[test]
    fn a_sample_taking_subcommand_without_a_sample_is_rejected() {
        // Derived from `takes_sample` rather than listed, so a fourth
        // sample-taking subcommand cannot be added without an answer
        // here. Record and replay need their flag first, or they fail on
        // that instead and never reach the question being asked.
        for command in Command::ALL.into_iter().filter(|c| c.takes_sample()) {
            let name = command.name();
            let mut line = vec![name];
            if let Some((flag, _)) = command.trace_flags() {
                line.extend_from_slice(&[flag, "walk.trace"]);
            }
            assert_eq!(
                parse(&arguments(&line)),
                Err(ParseError::MissingSample(name)),
                "`{name}` without a sample must be rejected, naming itself"
            );
            line.insert(0, "--json");
            assert_eq!(
                parse(&arguments(&line)),
                Err(ParseError::MissingSample(name)),
                "`--json {name}` must be rejected the same way"
            );
        }
    }

    #[test]
    fn the_sample_command_line_is_taken_verbatim_with_or_without_a_separator() {
        // The two spellings CI and a person respectively use; the sample
        // must not be able to tell them apart.
        let expected = Ok(running(
            "hello_triangle",
            &["--headless", "--frames", "600"],
        ));
        assert_eq!(
            parse(&arguments(&[
                "run",
                "hello_triangle",
                "--headless",
                "--frames",
                "600"
            ])),
            expected
        );
        assert_eq!(
            parse(&arguments(&[
                "run",
                "hello_triangle",
                "--",
                "--headless",
                "--frames",
                "600"
            ])),
            expected
        );
    }

    #[test]
    fn flags_this_binary_knows_still_reach_the_sample() {
        // Nothing after the sample name is claimed here — otherwise a
        // sample could never own a flag whose name renew also uses.
        assert_eq!(
            parse(&arguments(&[
                "run",
                "hello_triangle",
                "--json",
                "--smoke",
                "help"
            ])),
            Ok(running("hello_triangle", &["--json", "--smoke", "help"]))
        );
        // Before the sample name, the same flag is renew's.
        assert_eq!(
            parse(&arguments(&[
                "run",
                "--json",
                "hello_triangle",
                "--headless"
            ])),
            Ok(Parsed::Run(Invocation {
                json: true,
                sample: Some("hello_triangle".to_string()),
                sample_args: vec!["--headless".to_string()],
                ..plain(Command::Run)
            }))
        );
    }

    #[test]
    fn only_the_first_separator_is_the_separator() {
        // A sample wanting a literal `--` writes two, exactly as it would
        // through `cargo run`.
        assert_eq!(
            parse(&arguments(&["run", "sample", "--", "--", "x"])),
            Ok(running("sample", &["--", "x"]))
        );
        // Later ones are ordinary arguments, in place.
        assert_eq!(
            parse(&arguments(&["run", "sample", "-a", "--", "b"])),
            Ok(running("sample", &["-a", "--", "b"]))
        );
        // A sample can also be run with nothing at all.
        assert_eq!(
            parse(&arguments(&["run", "sample"])),
            Ok(running("sample", &[]))
        );
        assert_eq!(
            parse(&arguments(&["run", "sample", "--"])),
            Ok(running("sample", &[]))
        );
    }

    /// Two occurrences mean the union, and both survive.
    ///
    /// The same rule `--compare` follows, for the same reason: keeping
    /// only the last is how a caller who asked for a window *and* sound
    /// silently gets one of them, with nothing anywhere saying so.
    #[test]
    fn features_accumulate_across_occurrences() {
        assert_eq!(
            parse(&arguments(&[
                "--features",
                "window",
                "--features",
                "audio",
                "run",
                "glide"
            ])),
            Ok(Parsed::Run(Invocation {
                sample: Some("glide".to_string()),
                features: vec!["window".to_string(), "audio".to_string()],
                ..plain(Command::Run)
            }))
        );
    }

    /// The flag is accepted after the subcommand too, since it only has
    /// to precede the sample name -- everything after that name is the
    /// sample's.
    #[test]
    fn features_may_sit_on_either_side_of_the_subcommand() {
        let before = parse(&arguments(&["--features", "window", "run", "glide"]));
        let after = parse(&arguments(&["run", "--features", "window", "glide"]));
        assert_eq!(before, after, "position before the sample name is free");
    }

    /// After the sample name it belongs to the sample, not to cargo.
    ///
    /// This is the pass-through contract, and it has to hold for a flag
    /// renew itself knows -- otherwise the rule "everything after the
    /// sample name is the sample's" would have exceptions a reader must
    /// memorise.
    #[test]
    fn features_after_the_sample_name_belong_to_the_sample() {
        assert_eq!(
            parse(&arguments(&["run", "glide", "--features", "window"])),
            Ok(Parsed::Run(Invocation {
                sample: Some("glide".to_string()),
                sample_args: vec!["--features".to_string(), "window".to_string()],
                ..plain(Command::Run)
            }))
        );
    }

    /// Features belong to the subcommands that hand them to cargo — the
    /// sample-takers and the workspace verbs — and are refused everywhere
    /// else rather than ignored.
    #[test]
    fn features_reach_cargo_where_cargo_is_what_runs() {
        // Lint is here because clippy compiles what it lints.
        for command in ["build", "test", "bench", "lint"] {
            let parsed = parse(&arguments(&["--features", "window", command]));
            assert!(
                matches!(&parsed, Ok(Parsed::Run(invocation)) if invocation.features == ["window"]),
                "{command} accepts --features now that the envelope states coverage: {parsed:?}"
            );
        }
        for command in ["coverage", "check", "doctor", "modules"] {
            assert_eq!(
                parse(&arguments(&["--features", "window", command])),
                Err(ParseError::UnexpectedArgument("--features".to_string())),
                "{command} runs no cargo verb that answers to features"
            );
        }
    }

    /// The everything switch is for the workspace verbs alone.
    #[test]
    fn all_features_belongs_to_the_workspace_verbs() {
        for command in ["build", "test", "bench", "lint"] {
            let parsed = parse(&arguments(&["--all-features", command]));
            assert!(
                matches!(&parsed, Ok(Parsed::Run(invocation)) if invocation.all_features),
                "{command} accepts --all-features: {parsed:?}"
            );
        }
        assert_eq!(
            parse(&arguments(&["--all-features", "run", "glide"])),
            Err(ParseError::UnexpectedArgument("--all-features".to_string())),
            "a sample names its features; the everything switch is a workspace question"
        );
        assert_eq!(
            parse(&arguments(&["--all-features", "doctor"])),
            Err(ParseError::UnexpectedArgument("--all-features".to_string()))
        );
    }

    #[test]
    fn features_without_a_value_says_which_flag() {
        assert_eq!(
            parse(&arguments(&["--features"])),
            Err(ParseError::MissingValue("--features"))
        );
    }

    #[test]
    fn a_sample_name_is_never_read_as_a_subcommand() {
        // A sample called `build` is still the sample, because the first
        // free argument after `run` is a name, not a command.
        assert_eq!(
            parse(&arguments(&["run", "build"])),
            Ok(Parsed::Run(Invocation {
                sample: Some("build".to_string()),
                ..plain(Command::Run)
            }))
        );
    }

    #[test]
    fn unknown_command_is_rejected() {
        assert_eq!(
            parse(&arguments(&["deploy"])),
            Err(ParseError::UnknownCommand("deploy".to_string()))
        );
    }

    #[test]
    fn trailing_argument_is_rejected() {
        assert_eq!(
            parse(&arguments(&["build", "extra"])),
            Err(ParseError::UnexpectedArgument("extra".to_string()))
        );
    }

    #[test]
    fn missing_command_is_rejected() {
        assert_eq!(parse(&arguments(&[])), Err(ParseError::NoCommand));
        assert_eq!(parse(&arguments(&["--json"])), Err(ParseError::NoCommand));
    }

    #[test]
    fn help_short_circuits_in_any_position() {
        for list in [&["help"][..], &["--help"], &["-h"], &["build", "--help"]] {
            assert_eq!(parse(&arguments(list)), Ok(Parsed::Help { json: false }));
        }
    }

    #[test]
    fn help_sees_the_json_flag_in_either_order() {
        for list in [&["--json", "help"][..], &["help", "--json"]] {
            assert_eq!(parse(&arguments(list)), Ok(Parsed::Help { json: true }));
        }
    }

    #[test]
    fn arguments_after_help_are_ignored() {
        assert_eq!(
            parse(&arguments(&["help", "nonsense"])),
            Ok(Parsed::Help { json: false })
        );
    }

    #[test]
    fn help_swallows_the_smoke_and_report_flags_like_any_other_argument() {
        // Deliberate: help short-circuits everything except `--json`
        // (same rule as `help nonsense`), so the subcommand-specific
        // validation never runs and help still prints. `--report` still
        // eats its value, which is why the path never reaches the
        // subcommand slot.
        for list in [
            &["help", "--smoke"][..],
            &["--smoke", "--help"],
            &["help", "--report", "cov.json"],
            &["--report", "cov.json", "--help"],
        ] {
            assert_eq!(parse(&arguments(list)), Ok(Parsed::Help { json: false }));
        }
    }

    /// The command half is derived from `Command::ALL`, so it cannot rot.
    ///
    /// **The option half used to be three hardcoded strings under a name
    /// promising every option**, and five flags went undocumented while
    /// this passed. The flags are now checked against the parser's own
    /// match arms by `the_usage_text_documents_every_flag_the_parser_
    /// accepts` in `tests/workspace_lists.rs`; the three kept here are a
    /// cheap smoke test in the same file as the text, not the guarantee.
    /// The name says what is actually checked.
    #[test]
    fn usage_lists_every_command_and_explains_the_pass_through() {
        let text = usage();
        for command in Command::ALL {
            let name = command.name();
            assert!(text.contains(name), "usage text is missing `{name}`");
        }
        for option in ["--json", "--report", "--smoke"] {
            assert!(text.contains(option), "usage text is missing `{option}`");
        }
        // The pass-through rule is the one thing about this command line
        // a reader cannot guess, so it is spelled out rather than implied.
        assert!(
            text.contains("run <sample> [--] [sample arguments...]"),
            "usage text does not show run's shape"
        );
        assert!(
            text.contains("goes to the sample untouched"),
            "usage text does not explain the pass-through"
        );
    }

    #[test]
    fn every_parse_error_says_what_went_wrong() {
        for error in [
            ParseError::NoCommand,
            ParseError::UnknownCommand("deploy".to_string()),
            ParseError::UnexpectedArgument("extra".to_string()),
            ParseError::MissingValue("--report"),
            ParseError::MissingOption {
                command: "coverage",
                option: "--report <path>",
            },
            ParseError::MissingSample("record"),
        ] {
            assert!(!error.to_string().is_empty(), "{error:?}");
        }
    }

    /// The rendered wording, not merely its non-emptiness: these strings
    /// are what a person reads at exit 2, and a message that appends a
    /// placeholder to an option that already carries one — `--emit
    /// <path> or --compare <path>... <path>` — is a defect no
    /// structural comparison can see.
    #[test]
    fn a_missing_option_names_the_option_exactly_once() {
        assert_eq!(
            ParseError::MissingOption {
                command: "coverage",
                option: "--report <path>",
            }
            .to_string(),
            "`coverage` needs `--report <path>`"
        );
        let rendered = ParseError::MissingOption {
            command: "determinism",
            option: "--emit <path> or --compare <path>...",
        }
        .to_string();
        assert_eq!(
            rendered,
            "`determinism` needs `--emit <path> or --compare <path>...`"
        );
        assert!(
            !rendered.contains("... <path>"),
            "the option text is whole; nothing is appended to it: {rendered}"
        );
        // The one production site whose option is not a literal: the
        // trace flags. Whole text there too, or the message tells a
        // caller to pass a flag without saying it takes a value.
        for (line, expected) in [
            (["record", "input_echo"], "`record` needs `--output <path>`"),
            (["replay", "input_echo"], "`replay` needs `--input <path>`"),
        ] {
            let error = parse(&arguments(&line)).expect_err("the flag is required");
            assert_eq!(error.to_string(), expected);
        }
    }
}
