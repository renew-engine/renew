//! The project and asset subcommands, as library calls.
//!
//! Each subcommand here is a function from an [`Invocation`] to an
//! [`Outcome`]: a human summary plus the fields its JSON document carries.
//! Nothing in this module prints; the `renew` binary prints what comes
//! back, and the Model Context Protocol server returns the same outcome
//! as a tool result. Child processes (cargo, a built game) go through
//! [`process`], which bounds their run time and the output it keeps.

pub mod docs;
pub mod media;
pub mod navmesh;
pub mod process;
pub mod project;
pub mod templates;

use core::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::{Command, Invocation};
use crate::json::Value;

/// What a subcommand did.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// The run did what was asked (a build that compiled, a test run that
    /// passed, a file that was written).
    pub ok: bool,
    /// The human summary, one or more lines ending in a newline.
    pub text: String,
    /// The subcommand's own JSON fields, appended after the envelope.
    pub fields: Vec<(String, Value)>,
    /// A picture the run produced (capture mode), as PNG bytes.
    pub png: Option<Vec<u8>>,
}

impl Outcome {
    /// A successful outcome with this summary and these fields.
    #[must_use]
    pub fn ok(text: String, fields: Vec<(String, Value)>) -> Self {
        Self {
            ok: true,
            text,
            fields,
            png: None,
        }
    }

    /// The value of one of the outcome's fields.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }
}

/// Why a subcommand could not run at all (as opposed to running and
/// reporting a failure, which is an [`Outcome`] with `ok == false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskError(pub String);

impl TaskError {
    /// An error with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TaskError {}

/// Bounds on every child process a subcommand starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The longest one child may run before it is killed.
    pub timeout: Duration,
    /// The most bytes of each output stream kept; the rest is counted and
    /// dropped.
    pub output_bytes: usize,
    /// Pass `--offline` to cargo, so a build never reaches the network
    /// (it then needs every dependency already fetched).
    pub offline: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_mins(15),
            output_bytes: 1 << 20,
            offline: false,
        }
    }
}

/// Where a subcommand runs and what bounds it.
#[derive(Clone, Debug)]
pub struct Context {
    /// Relative paths in the invocation are resolved against this.
    pub cwd: PathBuf,
    /// Child-process bounds.
    pub limits: Limits,
    /// The engine checkout, when the caller knows it; otherwise found by
    /// [`project::engine_root`].
    pub engine: Option<PathBuf>,
}

impl Context {
    /// The process's own working directory and default limits.
    ///
    /// # Errors
    ///
    /// When the working directory cannot be read.
    pub fn from_environment() -> Result<Self, TaskError> {
        let cwd = std::env::current_dir().map_err(|error| {
            TaskError::new(format!("cannot read the working directory: {error}"))
        })?;
        Ok(Self {
            cwd,
            limits: Limits::default(),
            engine: None,
        })
    }

    /// `path` resolved against the working directory.
    #[must_use]
    pub fn path(&self, path: &str) -> PathBuf {
        let given = Path::new(path);
        if given.is_absolute() {
            given.to_path_buf()
        } else {
            self.cwd.join(given)
        }
    }
}

/// Receives progress from a long subcommand and can stop it.
pub trait Observer {
    /// One line of progress (a crate compiling, a run starting).
    fn progress(&mut self, message: &str);

    /// Whether the caller has asked for the work to stop. Polled while a
    /// child process runs; a `true` kills it.
    fn cancelled(&self) -> bool {
        false
    }
}

/// An observer that discards everything.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quiet;

impl Observer for Quiet {
    fn progress(&mut self, _message: &str) {}
}

/// An observer that writes progress lines to standard error.
#[derive(Clone, Copy, Debug)]
pub struct StderrObserver {
    enabled: bool,
}

impl StderrObserver {
    /// Writes when `enabled`, otherwise stays silent.
    #[must_use]
    pub const fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

impl Observer for StderrObserver {
    fn progress(&mut self, message: &str) {
        if self.enabled {
            use std::io::Write as _;
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "{message}");
        }
    }
}

/// The engine's LZ4 block codec as a pack codec, recorded as `"LZ4B"` —
/// the same id `renew_app::plugins::Lz4PackCodec` reads, so packs written
/// here mount with `AssetsPlugin::pack`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lz4Codec;

impl Lz4Codec {
    /// The id recorded with each entry this codec compressed.
    pub const ID: u32 = u32::from_le_bytes(*b"LZ4B");
}

impl renew_asset::PackCodec for Lz4Codec {
    fn id(&self) -> u32 {
        Self::ID
    }

    fn compress(&self, raw: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        renew_save::lz4::compress(raw, &mut out);
        Some(out)
    }

    fn decompress(&self, stored: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        renew_save::lz4::decompress(stored, raw_len, &mut out).ok()?;
        Some(out)
    }
}

/// Run one of this module's subcommands.
///
/// # Errors
///
/// [`TaskError`] when the subcommand could not run (a missing input, an
/// unreadable file, a malformed flag value), or when `invocation` names a
/// subcommand this module does not own.
pub fn run(
    invocation: &Invocation,
    context: &Context,
    observer: &mut dyn Observer,
) -> Result<Outcome, TaskError> {
    let options = &invocation.options;
    match invocation.command {
        Command::New => project::new_project(options, context),
        Command::Templates => Ok(templates::list()),
        Command::Compile => project::compile(options, context, observer),
        Command::ProjectTest => project::test(options, context, observer),
        Command::Headless => project::headless(options, context, observer),
        Command::Shot => project::shot(options, context, observer),
        Command::Doc => docs::doc(options, context),
        Command::Texture => media::texture(options, context),
        Command::Atlas => media::atlas(options, context),
        Command::FontBake => media::font_bake(options, context),
        Command::NavmeshBake => navmesh::bake(options, context),
        Command::AssetInfo => media::asset_info(options, context),
        Command::ImageInfo => media::image_info(options, context),
        Command::AudioInfo => media::audio_info(options, context),
        other => Err(TaskError::new(format!(
            "`{}` is not one of the project and asset subcommands",
            other.name()
        ))),
    }
}

/// A count as a JSON number.
pub(crate) fn number(value: usize) -> Value {
    Value::Number(i64::try_from(value).unwrap_or(i64::MAX))
}

/// A string field.
pub(crate) fn string(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

/// A field pair.
pub(crate) fn field(name: &str, value: Value) -> (String, Value) {
    (name.to_string(), value)
}

/// Parse `WxH`.
pub(crate) fn parse_size(text: &str, flag: &str) -> Result<(u32, u32), TaskError> {
    let parsed = text.split_once(['x', 'X']).and_then(|(w, h)| {
        let w: u32 = w.trim().parse().ok()?;
        let h: u32 = h.trim().parse().ok()?;
        (w > 0 && h > 0).then_some((w, h))
    });
    parsed.ok_or_else(|| {
        TaskError::new(format!(
            "{flag} {text}: expected WIDTHxHEIGHT, e.g. 1280x720"
        ))
    })
}

/// Parse a number flag.
pub(crate) fn parse_number<T: core::str::FromStr>(
    text: Option<&str>,
    flag: &str,
    default: T,
) -> Result<T, TaskError> {
    match text {
        None => Ok(default),
        Some(text) => text
            .trim()
            .parse()
            .map_err(|_| TaskError::new(format!("{flag} {text}: not a number this flag accepts"))),
    }
}

/// Read a file, refusing one larger than `cap` bytes before reading it.
pub(crate) fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, TaskError> {
    let size = std::fs::metadata(path)
        .map_err(|error| TaskError::new(format!("cannot read {}: {error}", path.display())))?
        .len();
    if size > cap {
        return Err(TaskError::new(format!(
            "{} is {size} bytes, more than the {cap} this reads",
            path.display()
        )));
    }
    std::fs::read(path)
        .map_err(|error| TaskError::new(format!("cannot read {}: {error}", path.display())))
}

/// Write a file, creating its directory.
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), TaskError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            TaskError::new(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    std::fs::write(path, bytes)
        .map_err(|error| TaskError::new(format!("cannot write {}: {error}", path.display())))
}

/// The largest input file the asset subcommands read: 1 GiB.
pub(crate) const MAX_INPUT_BYTES: u64 = 1 << 30;
