//! The one error type a run can end with, and the helper that turns any
//! other error into it with a sentence of context.

use core::fmt;
use std::path::PathBuf;

use crate::plugin::Stage;

/// Why a run could not start, or why it stopped.
///
/// Every variant names what went wrong in words a person can act on; the
/// framework wraps an error raised inside a hook or a system in
/// [`AppError::In`] so the report also says where.
///
/// Non-exhaustive: a later variant is not a breaking change, so a match
/// on it needs a wildcard arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum AppError {
    /// The command line could not be understood.
    Args {
        /// What was wrong with it.
        message: String,
    },
    /// The configuration asks for something that cannot run.
    Config {
        /// What was wrong with it.
        message: String,
    },
    /// A plugin could not be composed: a missing dependency, a
    /// duplicate, or a dependency cycle.
    Plugin {
        /// The plugin's name.
        plugin: &'static str,
        /// What was wrong.
        message: String,
    },
    /// A run mode or capability this build was compiled without.
    Unsupported {
        /// What was asked for, and the feature that provides it.
        what: &'static str,
    },
    /// The window loop was unavailable or failed.
    Window {
        /// The platform's description.
        message: String,
    },
    /// The GPU device or a render target failed.
    Device {
        /// What the framework was doing.
        context: &'static str,
        /// The rendering crate's description.
        message: String,
    },
    /// A file could not be read or written.
    Io {
        /// The file.
        path: PathBuf,
        /// The platform's description.
        message: String,
    },
    /// An input trace could not be loaded or written.
    Replay {
        /// What was wrong with it.
        message: String,
    },
    /// A system asked for a resource nothing inserted.
    MissingResource {
        /// The Rust type name of the resource.
        type_name: &'static str,
    },
    /// A headless or capture run that stopped short of its tick bound
    /// because the simulation stayed paused: the digest it would report
    /// is not the one asked for.
    Incomplete {
        /// Ticks that ran.
        ticks: u64,
        /// Ticks that were asked for.
        wanted: u64,
    },
    /// An error raised by game code.
    Game {
        /// What the game was doing.
        context: String,
        /// What went wrong.
        message: String,
    },
    /// Where an error surfaced: added by the framework around whatever a
    /// hook or a system returned.
    In {
        /// The stage that was running.
        stage: Stage,
        /// The system's name (`"game"` for the [`crate::Game`] hooks).
        system: &'static str,
        /// What it returned.
        source: Box<AppError>,
    },
}

impl AppError {
    /// A game error that is only a message.
    #[must_use]
    pub fn msg(message: impl Into<String>) -> Self {
        Self::Game {
            context: String::new(),
            message: message.into(),
        }
    }

    /// A game error: what was being done, and the error it met.
    #[must_use]
    pub fn game(context: impl Into<String>, error: impl fmt::Display) -> Self {
        Self::Game {
            context: context.into(),
            message: error.to_string(),
        }
    }

    /// A device error: what the framework was doing, and the error.
    #[cfg(any(feature = "gpu", feature = "audio"))]
    pub(crate) fn device(context: &'static str, error: &dyn fmt::Display) -> Self {
        Self::Device {
            context,
            message: error.to_string(),
        }
    }

    /// The exit code [`crate::App::main`] reports for this error: 2 for a
    /// command line that could not be understood, 1 for everything else.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Args { .. } => 2,
            _ => 1,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Args { message } => write!(f, "command line: {message}"),
            Self::Config { message } => write!(f, "configuration: {message}"),
            Self::Plugin { plugin, message } => write!(f, "plugin `{plugin}`: {message}"),
            Self::Unsupported { what } => write!(f, "not available in this build: {what}"),
            Self::Window { message } => write!(f, "window: {message}"),
            Self::Device { context, message } => write!(f, "{context}: {message}"),
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::Replay { message } => write!(f, "input trace: {message}"),
            Self::Incomplete { ticks, wanted } => write!(
                f,
                "the run stopped at tick {ticks} of {wanted}: the simulation stayed paused"
            ),
            Self::MissingResource { type_name } => {
                write!(f, "resource `{type_name}` was never inserted")
            }
            Self::Game { context, message } => {
                if context.is_empty() {
                    write!(f, "{message}")
                } else {
                    write!(f, "{context}: {message}")
                }
            }
            Self::In {
                stage,
                system,
                source,
            } => write!(f, "in {stage:?} / {system}: {source}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::In { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Turn any failure into an [`AppError`] with a sentence saying what was
/// being attempted.
///
/// ```
/// use renew_app::{AppError, ErrorContext};
///
/// fn parse(text: &str) -> Result<u32, AppError> {
///     text.parse::<u32>().context("reading the level number")
/// }
/// assert!(parse("7").is_ok());
/// assert!(parse("seven").unwrap_err().to_string().starts_with("reading the level number"));
/// ```
pub trait ErrorContext<T> {
    /// `Ok` passes through; a failure becomes [`AppError::Game`] carrying
    /// `what` and the original error's text.
    ///
    /// # Errors
    ///
    /// The original failure, wrapped.
    fn context(self, what: impl Into<String>) -> Result<T, AppError>;
}

impl<T, E: fmt::Display> ErrorContext<T> for Result<T, E> {
    fn context(self, what: impl Into<String>) -> Result<T, AppError> {
        self.map_err(|error| AppError::game(what, error))
    }
}

impl<T> ErrorContext<T> for Option<T> {
    fn context(self, what: impl Into<String>) -> Result<T, AppError> {
        self.ok_or_else(|| AppError::game(what, "nothing was there"))
    }
}

#[cfg(all(test, any(feature = "gpu", feature = "audio")))]
mod tests {
    use super::*;

    #[test]
    fn a_device_error_names_what_was_being_done_and_the_drivers_words() {
        let error = AppError::device("bringing up the device", &"out of memory");
        assert_eq!(error.to_string(), "bringing up the device: out of memory");
        assert_eq!(error.exit_code(), 1);
    }
}
