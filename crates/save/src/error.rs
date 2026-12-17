//! Every way a save can be refused.

use crate::lz4::Lz4Error;
use core::fmt;
use renew_platform::fs::FsError;
use std::path::PathBuf;

/// Why a save, a journal or a settings file was refused.
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveError {
    /// The filesystem refused an operation.
    Fs(FsError),

    // -- Binary reader and writer ---------------------------------------
    /// A read ran past the end of the data.
    UnexpectedEnd {
        /// Offset the read started at.
        at: usize,
        /// Bytes the read needed.
        wanted: usize,
    },
    /// A boolean byte was neither 0 nor 1.
    InvalidBool {
        /// Offset of the byte.
        at: usize,
    },
    /// A variable-length integer ran past 64 bits or was padded.
    InvalidVarint {
        /// Offset the integer starts at.
        at: usize,
    },
    /// A string is not UTF-8.
    InvalidUtf8 {
        /// Offset of the string's bytes.
        at: usize,
    },
    /// Data was left over where the format ends.
    TrailingBytes {
        /// How many bytes were left.
        count: usize,
    },
    /// A length-prefixed record is larger than its 32-bit prefix can
    /// say.
    RecordTooLarge {
        /// The size that did not fit, in bytes.
        len: usize,
    },

    // -- Container -------------------------------------------------------
    /// The bytes do not start with the container's magic number.
    BadMagic,
    /// The container was written by a format revision this reader does
    /// not know.
    UnsupportedContainer {
        /// The revision the file declares.
        version: u16,
    },
    /// The file belongs to a different application.
    WrongApp {
        /// The tag the file carries.
        found: [u8; 4],
        /// The tag the caller expects.
        wanted: [u8; 4],
    },
    /// The file is shorter than its header says it is.
    Truncated {
        /// Length the header declares.
        expected: u64,
        /// Length actually present.
        found: u64,
    },
    /// The header's checksum does not match its bytes.
    HeaderChecksum,
    /// The section table's checksum does not match its bytes.
    TableChecksum,
    /// The whole-file hash does not match.
    FileChecksum,
    /// The section table itself is malformed (the reason says how).
    MalformedTable {
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A section's bytes do not match its checksum.
    SectionChecksum {
        /// The section's name.
        name: String,
    },
    /// A section's compressed bytes are malformed.
    Lz4 {
        /// The section's name.
        name: String,
        /// What the decompressor refused.
        error: Lz4Error,
    },
    /// The file declares more than a [`Limits`](crate::Limits) value
    /// allows.
    LimitExceeded {
        /// Which limit.
        what: &'static str,
        /// The limit's value.
        limit: u64,
        /// What the file declares.
        found: u64,
    },
    /// A section name is empty, too long or has characters outside
    /// printable ASCII.
    InvalidSectionName {
        /// The name.
        name: String,
    },
    /// Two sections share a name.
    DuplicateSection {
        /// The name.
        name: String,
    },
    /// A section the caller needs is not in the file.
    MissingSection {
        /// The name.
        name: String,
    },
    /// Record data is not a whole number of records.
    InvalidStride {
        /// The section's name.
        name: String,
        /// Bytes per record.
        stride: u32,
        /// Bytes of data.
        len: u64,
    },

    // -- Versions --------------------------------------------------------
    /// The file was written by a newer version of the application.
    NewerVersion {
        /// The version the file declares.
        found: u32,
        /// The newest version this build reads.
        supported: u32,
    },
    /// A section was written by a newer version of the application.
    NewerSection {
        /// The section's name.
        name: String,
        /// The version the section declares.
        found: u32,
        /// The newest version this build reads.
        supported: u32,
    },
    /// No migration step leads from a section's version to the one
    /// wanted.
    NoMigration {
        /// The section's name.
        section: String,
        /// The version the data is at.
        from: u32,
        /// The version wanted.
        to: u32,
    },
    /// File migration steps exist past the file's application version,
    /// but none starts at that version (a gap in the chain), or the one
    /// that does overshoots the version wanted. The file is left
    /// unstamped rather than marked current without those steps.
    NoFileMigration {
        /// The application version the file is at.
        from: u32,
        /// The application version wanted.
        to: u32,
    },
    /// A migration step was registered that does not move forward.
    InvalidMigration {
        /// The version the step starts from.
        from: u32,
        /// The version it claims to produce.
        to: u32,
    },
    /// A migration step refused the data (the message says why).
    MigrationFailed {
        /// The section or step that failed.
        section: String,
        /// The step's own explanation.
        message: String,
    },

    // -- Files, slots, journal ------------------------------------------
    /// Neither the file nor any backup of it exists.
    Missing {
        /// The primary path.
        path: PathBuf,
    },
    /// The file and every backup of it were refused.
    NoValidCopy {
        /// The primary path.
        path: PathBuf,
        /// How many copies were examined and refused.
        rejected: u32,
    },
    /// A slot name would not make a safe file name.
    InvalidSlotName {
        /// The name.
        name: String,
    },
    /// The journal file does not start with a valid journal header.
    JournalHeader {
        /// The journal's path.
        path: PathBuf,
    },
    /// A journal payload is larger than the journal accepts.
    JournalRecordTooLarge {
        /// Payload size, in bytes.
        len: usize,
        /// The most the journal accepts.
        limit: usize,
    },
    /// An append would grow the journal past the size
    /// [`Journal::open`](crate::Journal::open) reads; compact first.
    JournalFull {
        /// The size the journal would reach, in bytes.
        len: u64,
        /// The largest journal file that can be reopened.
        limit: u64,
    },

    // -- Settings --------------------------------------------------------
    /// A setting was read or written that was never defined.
    UnknownSetting {
        /// The key.
        key: String,
    },
    /// A setting was read or written as the wrong type.
    SettingType {
        /// The key.
        key: String,
        /// The type the setting was defined with.
        defined: &'static str,
        /// The type the caller used.
        used: &'static str,
    },
    /// A value lies outside the range or choices its setting allows.
    SettingRange {
        /// The key.
        key: String,
    },
    /// A settings file is not a JSON object (the message says why).
    SettingsFormat {
        /// The reader's explanation.
        message: String,
    },
}

impl fmt::Display for SaveError {
    #[expect(clippy::too_many_lines, reason = "one short arm per variant")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tag = |tag: &[u8; 4]| String::from_utf8_lossy(tag).into_owned();
        match self {
            Self::Fs(error) => error.fmt(f),
            Self::UnexpectedEnd { at, wanted } => {
                write!(
                    f,
                    "the data ends at offset {at} where {wanted} more bytes are needed"
                )
            }
            Self::InvalidBool { at } => write!(f, "the byte at offset {at} is not a boolean"),
            Self::InvalidVarint { at } => {
                write!(f, "the variable-length integer at offset {at} is malformed")
            }
            Self::InvalidUtf8 { at } => write!(f, "the string at offset {at} is not UTF-8"),
            Self::TrailingBytes { count } => write!(f, "{count} bytes follow the end of the data"),
            Self::RecordTooLarge { len } => {
                write!(f, "a record of {len} bytes does not fit a 32-bit length")
            }
            Self::BadMagic => f.write_str("the file is not a save container"),
            Self::UnsupportedContainer { version } => {
                write!(f, "container revision {version} is not supported")
            }
            Self::WrongApp { found, wanted } => write!(
                f,
                "the file belongs to application {:?}, not {:?}",
                tag(found),
                tag(wanted)
            ),
            Self::Truncated { expected, found } => {
                write!(f, "the file is {found} bytes long and declares {expected}")
            }
            Self::HeaderChecksum => f.write_str("the header checksum does not match"),
            Self::TableChecksum => f.write_str("the section table checksum does not match"),
            Self::FileChecksum => f.write_str("the file hash does not match"),
            Self::MalformedTable { reason } => {
                write!(f, "the section table is malformed: {reason}")
            }
            Self::SectionChecksum { name } => {
                write!(f, "section {name:?} does not match its checksum")
            }
            Self::Lz4 { name, error } => write!(f, "section {name:?} does not decompress: {error}"),
            Self::LimitExceeded { what, limit, found } => {
                write!(f, "{what} is {found}, over the limit of {limit}")
            }
            Self::InvalidSectionName { name } => write!(f, "{name:?} is not a valid section name"),
            Self::DuplicateSection { name } => write!(f, "section {name:?} appears twice"),
            Self::MissingSection { name } => write!(f, "section {name:?} is missing"),
            Self::InvalidStride { name, stride, len } => write!(
                f,
                "section {name:?}: {len} bytes are not a whole number of {stride}-byte records"
            ),
            Self::NewerVersion { found, supported } => write!(
                f,
                "the file is version {found}; this build reads up to version {supported}"
            ),
            Self::NewerSection {
                name,
                found,
                supported,
            } => write!(
                f,
                "section {name:?} is version {found}; this build reads up to version {supported}"
            ),
            Self::NoMigration { section, from, to } => write!(
                f,
                "section {section:?} cannot be migrated from version {from} to {to}"
            ),
            Self::NoFileMigration { from, to } => write!(
                f,
                "no file migration step leads from application version {from} towards {to}"
            ),
            Self::JournalFull { len, limit } => write!(
                f,
                "the journal would grow to {len} bytes, over the {limit} it can be reopened with: compact it"
            ),
            Self::InvalidMigration { from, to } => {
                write!(
                    f,
                    "a migration from version {from} to {to} does not move forward"
                )
            }
            Self::MigrationFailed { section, message } => {
                write!(f, "migrating {section:?} failed: {message}")
            }
            Self::Missing { path } => write!(f, "no file and no backup: {}", path.display()),
            Self::NoValidCopy { path, rejected } => {
                write!(f, "all {rejected} copies were refused: {}", path.display())
            }
            Self::InvalidSlotName { name } => write!(f, "{name:?} is not a valid slot name"),
            Self::JournalHeader { path } => write!(f, "not a journal: {}", path.display()),
            Self::JournalRecordTooLarge { len, limit } => {
                write!(
                    f,
                    "a journal record of {len} bytes is over the limit of {limit}"
                )
            }
            Self::UnknownSetting { key } => write!(f, "setting {key:?} is not defined"),
            Self::SettingType { key, defined, used } => {
                write!(f, "setting {key:?} is {defined}, not {used}")
            }
            Self::SettingRange { key } => {
                write!(f, "the value is out of range for setting {key:?}")
            }
            Self::SettingsFormat { message } => {
                write!(f, "the settings file is malformed: {message}")
            }
        }
    }
}

impl core::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Fs(error) => Some(error),
            Self::Lz4 { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl From<FsError> for SaveError {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::error::Error as _;

    #[test]
    #[expect(clippy::too_many_lines, reason = "one case per variant")]
    fn every_variant_says_what_went_wrong() {
        let path = PathBuf::from("a/b.sav");
        let name = || "world".to_owned();
        let cases: Vec<(SaveError, String)> = vec![
            (
                SaveError::UnexpectedEnd { at: 3, wanted: 4 },
                "the data ends at offset 3 where 4 more bytes are needed".into(),
            ),
            (
                SaveError::InvalidBool { at: 2 },
                "the byte at offset 2 is not a boolean".into(),
            ),
            (
                SaveError::InvalidVarint { at: 5 },
                "the variable-length integer at offset 5 is malformed".into(),
            ),
            (
                SaveError::InvalidUtf8 { at: 6 },
                "the string at offset 6 is not UTF-8".into(),
            ),
            (
                SaveError::TrailingBytes { count: 7 },
                "7 bytes follow the end of the data".into(),
            ),
            (
                SaveError::RecordTooLarge { len: 9 },
                "a record of 9 bytes does not fit a 32-bit length".into(),
            ),
            (
                SaveError::BadMagic,
                "the file is not a save container".into(),
            ),
            (
                SaveError::UnsupportedContainer { version: 4 },
                "container revision 4 is not supported".into(),
            ),
            (
                SaveError::WrongApp {
                    found: *b"ABCD",
                    wanted: *b"WXYZ",
                },
                "the file belongs to application \"ABCD\", not \"WXYZ\"".into(),
            ),
            (
                SaveError::Truncated {
                    expected: 10,
                    found: 4,
                },
                "the file is 4 bytes long and declares 10".into(),
            ),
            (
                SaveError::HeaderChecksum,
                "the header checksum does not match".into(),
            ),
            (
                SaveError::TableChecksum,
                "the section table checksum does not match".into(),
            ),
            (
                SaveError::FileChecksum,
                "the file hash does not match".into(),
            ),
            (
                SaveError::MalformedTable { reason: "odd" },
                "the section table is malformed: odd".into(),
            ),
            (
                SaveError::SectionChecksum { name: name() },
                "section \"world\" does not match its checksum".into(),
            ),
            (
                SaveError::Lz4 {
                    name: name(),
                    error: Lz4Error::OutputOverrun,
                },
                "section \"world\" does not decompress: the block holds more than its declared length"
                    .into(),
            ),
            (
                SaveError::LimitExceeded {
                    what: "the size",
                    limit: 1,
                    found: 2,
                },
                "the size is 2, over the limit of 1".into(),
            ),
            (
                SaveError::InvalidSectionName { name: name() },
                "\"world\" is not a valid section name".into(),
            ),
            (
                SaveError::DuplicateSection { name: name() },
                "section \"world\" appears twice".into(),
            ),
            (
                SaveError::MissingSection { name: name() },
                "section \"world\" is missing".into(),
            ),
            (
                SaveError::InvalidStride {
                    name: name(),
                    stride: 8,
                    len: 12,
                },
                "section \"world\": 12 bytes are not a whole number of 8-byte records".into(),
            ),
            (
                SaveError::NewerVersion {
                    found: 5,
                    supported: 3,
                },
                "the file is version 5; this build reads up to version 3".into(),
            ),
            (
                SaveError::NewerSection {
                    name: name(),
                    found: 5,
                    supported: 3,
                },
                "section \"world\" is version 5; this build reads up to version 3".into(),
            ),
            (
                SaveError::NoMigration {
                    section: name(),
                    from: 1,
                    to: 3,
                },
                "section \"world\" cannot be migrated from version 1 to 3".into(),
            ),
            (
                SaveError::NoFileMigration { from: 1, to: 3 },
                "no file migration step leads from application version 1 towards 3".into(),
            ),
            (
                SaveError::InvalidMigration { from: 2, to: 2 },
                "a migration from version 2 to 2 does not move forward".into(),
            ),
            (
                SaveError::MigrationFailed {
                    section: name(),
                    message: "bad".into(),
                },
                "migrating \"world\" failed: bad".into(),
            ),
            (
                SaveError::Missing { path: path.clone() },
                format!("no file and no backup: {}", path.display()),
            ),
            (
                SaveError::NoValidCopy {
                    path: path.clone(),
                    rejected: 2,
                },
                format!("all 2 copies were refused: {}", path.display()),
            ),
            (
                SaveError::InvalidSlotName { name: name() },
                "\"world\" is not a valid slot name".into(),
            ),
            (
                SaveError::JournalHeader { path: path.clone() },
                format!("not a journal: {}", path.display()),
            ),
            (
                SaveError::JournalRecordTooLarge { len: 9, limit: 3 },
                "a journal record of 9 bytes is over the limit of 3".into(),
            ),
            (
                SaveError::JournalFull { len: 9, limit: 3 },
                "the journal would grow to 9 bytes, over the 3 it can be reopened with: compact it"
                    .into(),
            ),
            (
                SaveError::UnknownSetting { key: "k".into() },
                "setting \"k\" is not defined".into(),
            ),
            (
                SaveError::SettingType {
                    key: "k".into(),
                    defined: "text",
                    used: "a number",
                },
                "setting \"k\" is text, not a number".into(),
            ),
            (
                SaveError::SettingRange { key: "k".into() },
                "the value is out of range for setting \"k\"".into(),
            ),
            (
                SaveError::SettingsFormat {
                    message: "eof".into(),
                },
                "the settings file is malformed: eof".into(),
            ),
        ];
        for (error, text) in &cases {
            assert_eq!(&error.to_string(), text);
            assert!(error.source().is_none() || matches!(error, SaveError::Lz4 { .. }));
        }
    }

    #[test]
    fn fs_and_lz4_errors_are_the_source() {
        let fs = FsError::NotFound {
            path: PathBuf::from("x"),
        };
        let shown = fs.to_string();
        let error = SaveError::from(fs);
        assert_eq!(error.to_string(), shown);
        assert!(error.source().is_some());
        let lz4 = SaveError::Lz4 {
            name: "n".into(),
            error: Lz4Error::TruncatedInput,
        };
        assert_eq!(
            lz4.source().map(ToString::to_string),
            Some("the block ends inside a sequence".to_owned())
        );
    }
}
