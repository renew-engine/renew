//! Every way localisation data can be refused.

use core::fmt;

/// Why a locale tag, a message pattern or a string table was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum L10nError {
    /// A locale tag is not `language[-Script][-REGION]`.
    InvalidLocale {
        /// The tag as given.
        tag: String,
    },
    /// A message pattern is malformed.
    InvalidMessage {
        /// Byte offset in the pattern where the problem was found.
        at: usize,
        /// What is wrong, in words.
        reason: &'static str,
    },
    /// A CSV string table could not be read.
    Csv(renew_csv::CsvError),
    /// A JSON string table could not be read.
    Json(renew_json::relaxed::RelaxedError),
    /// A table has the wrong shape (the reason says how).
    InvalidTable {
        /// What is wrong, in words.
        reason: &'static str,
    },
}

impl fmt::Display for L10nError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLocale { tag } => write!(f, "{tag:?} is not a locale tag"),
            Self::InvalidMessage { at, reason } => {
                write!(f, "malformed message at byte {at}: {reason}")
            }
            Self::Csv(error) => write!(f, "string table: {error}"),
            Self::Json(error) => write!(f, "string table: {error}"),
            Self::InvalidTable { reason } => write!(f, "string table: {reason}"),
        }
    }
}

impl core::error::Error for L10nError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Csv(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<renew_csv::CsvError> for L10nError {
    fn from(error: renew_csv::CsvError) -> Self {
        Self::Csv(error)
    }
}

impl From<renew_json::relaxed::RelaxedError> for L10nError {
    fn from(error: renew_json::relaxed::RelaxedError) -> Self {
        Self::Json(error)
    }
}
