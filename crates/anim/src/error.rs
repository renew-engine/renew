//! The crate's error type.

use core::fmt;

/// What went wrong building or decoding animation data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnimError {
    /// A skeleton may hold at most 65 535 joints.
    TooManyJoints,
    /// A joint or socket name was used twice.
    DuplicateName(String),
    /// A name that was looked up does not exist.
    UnknownName(String),
    /// A joint index is not below the joint count.
    JointOutOfRange {
        /// The offending index.
        joint: usize,
        /// How many joints there are.
        count: usize,
    },
    /// A rest pose has a collapsed axis, so no inverse bind matrix exists.
    SingularBind {
        /// The joint whose model-space rest matrix cannot be inverted.
        joint: usize,
    },
    /// A track, curve or table was given no entries.
    Empty,
    /// A value array's length does not match its key count.
    LengthMismatch {
        /// The number of scalars the key count calls for.
        expected: usize,
        /// The number supplied.
        found: usize,
    },
    /// Key times must be non-negative and strictly increasing.
    TimesNotIncreasing,
    /// The same joint channel or curve name was supplied twice.
    DuplicateChannel,
    /// A parameter of a builder is outside its documented range.
    InvalidParameter(&'static str),
    /// A graph description refers to something that does not exist or is
    /// otherwise inconsistent; the text names what.
    InvalidGraph(&'static str),
    /// Encoded bytes failed validation; the text names the first failure.
    Malformed(&'static str),
}

impl fmt::Display for AnimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyJoints => write!(f, "a skeleton holds at most 65535 joints"),
            Self::DuplicateName(name) => write!(f, "the name `{name}` is used twice"),
            Self::UnknownName(name) => write!(f, "nothing is named `{name}`"),
            Self::JointOutOfRange { joint, count } => {
                write!(f, "joint {joint} is out of range for {count} joints")
            }
            Self::SingularBind { joint } => {
                write!(f, "the rest pose of joint {joint} cannot be inverted")
            }
            Self::Empty => write!(f, "a track or table has no entries"),
            Self::LengthMismatch { expected, found } => {
                write!(f, "expected {expected} values, found {found}")
            }
            Self::TimesNotIncreasing => {
                write!(f, "key times must be non-negative and strictly increasing")
            }
            Self::DuplicateChannel => write!(f, "the same channel was supplied twice"),
            Self::InvalidParameter(what) => write!(f, "invalid parameter: {what}"),
            Self::InvalidGraph(what) => write!(f, "invalid graph: {what}"),
            Self::Malformed(what) => write!(f, "malformed data: {what}"),
        }
    }
}

impl std::error::Error for AnimError {}
