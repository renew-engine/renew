//! Virtual asset paths and glob patterns.
//!
//! Every path the asset system sees is *virtual*: forward slashes, no
//! leading slash, no `.` or `..` segments, case-sensitive. Normalisation is
//! total — any string becomes a valid path — so a path can never climb out
//! of the source it is resolved against.

use core::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The longest path [`sanitize`] accepts, in bytes.
pub const MAX_PATH_BYTES: usize = 1024;

/// The longest single segment [`sanitize`] accepts, in bytes.
pub const MAX_SEGMENT_BYTES: usize = 255;

/// Why [`sanitize`] refused a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    /// Nothing is left once separators and `.` segments are removed.
    Empty,
    /// The path starts with a separator: an absolute path, a network
    /// share or a device path.
    Absolute,
    /// The path has a `..` segment.
    Parent,
    /// A segment holds a character no portable file name may contain: a
    /// control character or one of `: * ? " < > |`. The colon is what
    /// drive prefixes and alternate data streams are spelled with.
    Character {
        /// The offending segment.
        segment: String,
        /// The character that is not allowed.
        character: char,
    },
    /// A segment ends in a dot or a space, which some file systems drop
    /// silently — so two spellings would name one file.
    TrailingDotOrSpace {
        /// The offending segment.
        segment: String,
    },
    /// A segment is a device name (`CON`, `NUL`, `COM1`, …), with or
    /// without an extension.
    Reserved {
        /// The offending segment.
        segment: String,
    },
    /// The path, or one segment of it, is longer than the limit.
    TooLong {
        /// The length in bytes that was refused.
        len: usize,
    },
    /// Joined to a root directory, the path would not stay under it.
    OutsideRoot,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the path is empty"),
            Self::Absolute => f.write_str("absolute, network and device paths are not allowed"),
            Self::Parent => f.write_str("`..` segments are not allowed"),
            Self::Character { segment, character } => write!(
                f,
                "`{}` contains {character:?}, which a file name may not",
                segment.escape_debug()
            ),
            Self::TrailingDotOrSpace { segment } => {
                write!(f, "`{}` ends in a dot or a space", segment.escape_debug())
            }
            Self::Reserved { segment } => {
                write!(f, "`{segment}` is a reserved device name")
            }
            Self::TooLong { len } => write!(
                f,
                "{len} bytes is longer than a path ({MAX_PATH_BYTES}) or a segment ({MAX_SEGMENT_BYTES}) may be"
            ),
            Self::OutsideRoot => f.write_str("the path does not stay under its root"),
        }
    }
}

impl std::error::Error for PathError {}

/// The one gate between a path that came from data and a place bytes are
/// read from. Every source in this crate passes what it is asked for
/// through here before touching a file, a pack index or a map.
///
/// Both `/` and `\` separate segments; empty and `.` segments are
/// dropped. Everything else that is not a plain relative path of
/// portable file names is refused, on every operating system alike:
///
/// - a leading separator (absolute paths, `\\server\share`,
///   `\\?\…`, `\\.\…`);
/// - a `..` segment (fold those lexically first, with [`normalize`] or
///   [`AssetPath`], which never climb above the root);
/// - `:` anywhere (drive prefixes such as `C:`, alternate data streams),
///   control characters, and `* ? " < > |`;
/// - a segment ending in `.` or a space;
/// - device names (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`,
///   `LPT0`–`LPT9`, `CONIN$`, `CONOUT$`), in any letter case, with or
///   without an extension;
/// - anything longer than [`MAX_PATH_BYTES`], or a segment longer than
///   [`MAX_SEGMENT_BYTES`].
///
/// The result uses `/` only and has no leading or trailing separator.
///
/// # Errors
///
/// The [`PathError`] naming the first rule the path broke.
pub fn sanitize(raw: &str) -> Result<String, PathError> {
    if raw.len() > MAX_PATH_BYTES {
        return Err(PathError::TooLong { len: raw.len() });
    }
    if raw.starts_with(['/', '\\']) {
        return Err(PathError::Absolute);
    }
    let mut clean = String::with_capacity(raw.len());
    for segment in raw.split(['/', '\\']) {
        match segment {
            "" | "." => continue,
            ".." => return Err(PathError::Parent),
            _ => check_segment(segment)?,
        }
        if !clean.is_empty() {
            clean.push('/');
        }
        clean.push_str(segment);
    }
    if clean.is_empty() {
        return Err(PathError::Empty);
    }
    Ok(clean)
}

/// Whether one segment is a portable file name.
fn check_segment(segment: &str) -> Result<(), PathError> {
    if segment.len() > MAX_SEGMENT_BYTES {
        return Err(PathError::TooLong { len: segment.len() });
    }
    let forbidden =
        |c: &char| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|');
    if let Some(character) = segment.chars().find(forbidden) {
        return Err(PathError::Character {
            segment: segment.to_string(),
            character,
        });
    }
    if segment.ends_with(['.', ' ']) {
        return Err(PathError::TrailingDotOrSpace {
            segment: segment.to_string(),
        });
    }
    // A device name is recognised by the part before the first dot,
    // whatever follows it and whatever its letter case.
    let stem = segment.split('.').next().unwrap_or(segment).trim_end();
    if is_device_name(stem) {
        return Err(PathError::Reserved {
            segment: segment.to_string(),
        });
    }
    Ok(())
}

/// Whether `stem` names a device rather than a file on Windows.
fn is_device_name(stem: &str) -> bool {
    const PLAIN: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    if PLAIN.iter().any(|name| stem.eq_ignore_ascii_case(name)) {
        return true;
    }
    let Some((port, number)) = stem.split_at_checked(3) else {
        return false;
    };
    let mut digits = number.chars();
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && matches!(
            (digits.next(), digits.next()),
            (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
        )
}

/// The real path of `relative` under the directory `root`: the path is
/// passed through [`sanitize`], joined one plain segment at a time, and
/// the result is checked to still lie under `root`. This is the only way
/// a path from data should ever be joined to a directory.
///
/// The check is lexical. A link placed inside `root` by whoever owns the
/// disk is followed like any other directory.
///
/// # Errors
///
/// The [`PathError`] from [`sanitize`], or [`PathError::OutsideRoot`].
pub fn rooted(root: &Path, relative: &str) -> Result<PathBuf, PathError> {
    let clean = sanitize(relative)?;
    let mut real = root.to_path_buf();
    let mut plain = true;
    for segment in clean.split('/') {
        // On every host a sanitised segment must be exactly one normal
        // component; anything else could replace what was built so far.
        let mut components = Path::new(segment).components();
        plain &= matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(_)), None)
        );
        real.push(segment);
    }
    (plain && real.starts_with(root) && real != root)
        .then_some(real)
        .ok_or(PathError::OutsideRoot)
}

/// Normalise a raw path: `\` becomes `/`, empty and `.` segments are
/// dropped, `..` removes the segment before it (and is dropped at the
/// root), and there is no leading or trailing slash.
#[must_use]
pub fn normalize(raw: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    segments.join("/")
}

/// A normalised virtual path with an optional sub-asset label, written
/// `folder/file.ext#label`.
///
/// Cheap to clone (one shared allocation). Ordering and equality are by
/// the full text, label included.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetPath {
    /// `path` or `path#label`.
    full: Arc<str>,
    /// Byte length of the path part; equal to `full.len()` without a label.
    split: usize,
}

impl Default for AssetPath {
    fn default() -> Self {
        Self {
            full: Arc::from(""),
            split: 0,
        }
    }
}

impl AssetPath {
    /// Parse and normalise `raw`. The text after the last `#` is the
    /// label; an empty label is no label.
    #[must_use]
    pub fn new(raw: &str) -> Self {
        let (path, label) = match raw.rsplit_once('#') {
            Some((path, label)) => (path, label),
            None => (raw, ""),
        };
        Self::from_parts(&normalize(path), label)
    }

    /// The path of a file whose name is taken as it is: nothing in it is
    /// read as a label, so a file called `notes#1.txt` can be named. Use
    /// this for names that come from a listing or a manifest; add a label
    /// with [`AssetPath::with_label`].
    #[must_use]
    pub fn from_file(raw: &str) -> Self {
        Self::from_parts(&normalize(raw), "")
    }

    /// Build from an already normalised path and a label (empty for none).
    fn from_parts(path: &str, label: &str) -> Self {
        if label.is_empty() {
            Self {
                full: Arc::from(path),
                split: path.len(),
            }
        } else {
            Self {
                full: Arc::from(format!("{path}#{label}")),
                split: path.len(),
            }
        }
    }

    /// The file part, without the label: `models/robot.glb`.
    #[must_use]
    pub fn path(&self) -> &str {
        self.full.get(..self.split).unwrap_or("")
    }

    /// The sub-asset label, if any: `mesh0`.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.full.get(self.split + 1..).filter(|l| !l.is_empty())
    }

    /// The whole text, label included.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.full
    }

    /// Whether this is the empty path (used for assets made at runtime).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.full.is_empty()
    }

    /// The last segment of the file part: `robot.glb`.
    #[must_use]
    pub fn file_name(&self) -> &str {
        let path = self.path();
        path.rsplit_once('/').map_or(path, |(_, name)| name)
    }

    /// The text after the last `.` of the file name, as written (not
    /// lower-cased). A leading dot (`.hidden`) is not an extension.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        match self.file_name().rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => Some(extension),
            _ => None,
        }
    }

    /// Every extension the file name could be matched by, longest first:
    /// `level.scene.json` gives `scene.json`, then `json`. As written,
    /// not lower-cased.
    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        let name = self.file_name();
        // A leading dot marks a hidden file, not an extension.
        let body = name.strip_prefix('.').unwrap_or(name);
        body.match_indices('.')
            .filter_map(move |(dot, _)| body.get(dot + 1..))
            .filter(|extension| !extension.is_empty())
    }

    /// The folder holding the file: `models`. Empty at the root.
    #[must_use]
    pub fn parent(&self) -> &str {
        self.path()
            .rsplit_once('/')
            .map_or("", |(parent, _)| parent)
    }

    /// Resolve `relative` against this asset's folder. A leading `/`
    /// makes it absolute. A `#label` in `relative` is kept.
    #[must_use]
    pub fn resolve(&self, relative: &str) -> Self {
        if relative.starts_with(['/', '\\']) {
            Self::new(relative)
        } else {
            Self::new(&format!("{}/{relative}", self.parent()))
        }
    }

    /// Resolve the file name `relative` against this asset's folder, as
    /// [`AssetPath::resolve`] does, but take it whole: a `#` in it is part
    /// of the name, as with [`AssetPath::from_file`].
    #[must_use]
    pub fn resolve_file(&self, relative: &str) -> Self {
        if relative.starts_with(['/', '\\']) {
            Self::from_file(relative)
        } else {
            Self::from_file(&format!("{}/{relative}", self.parent()))
        }
    }

    /// The same file with `label` as its sub-asset label.
    #[must_use]
    pub fn with_label(&self, label: &str) -> Self {
        Self::from_parts(self.path(), label)
    }

    /// The same file without a label.
    #[must_use]
    pub fn without_label(&self) -> Self {
        if self.label().is_none() && self.split == self.full.len() {
            self.clone()
        } else {
            Self::from_parts(self.path(), "")
        }
    }
}

impl fmt::Display for AssetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.full)
    }
}

impl fmt::Debug for AssetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AssetPath({:?})", &*self.full)
    }
}

impl From<&str> for AssetPath {
    fn from(raw: &str) -> Self {
        Self::new(raw)
    }
}

impl From<String> for AssetPath {
    fn from(raw: String) -> Self {
        Self::new(&raw)
    }
}

impl From<&String> for AssetPath {
    fn from(raw: &String) -> Self {
        Self::new(raw)
    }
}

impl From<&AssetPath> for AssetPath {
    fn from(path: &AssetPath) -> Self {
        path.clone()
    }
}

/// Why a glob pattern was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GlobError {
    /// A `[` with no closing `]`.
    UnclosedClass {
        /// The pattern as given.
        pattern: String,
    },
    /// A `{` with no closing `}`, or a `}` with no opening `{`.
    UnbalancedBrace {
        /// The pattern as given.
        pattern: String,
    },
    /// The pattern is longer than a pattern may be, or has more brace
    /// groups than one may have.
    TooLong {
        /// The length of the pattern in bytes.
        len: usize,
        /// The longest a pattern may be, in bytes.
        limit: usize,
    },
    /// Brace alternatives multiply out to more patterns than the limit.
    TooManyAlternatives {
        /// The pattern as given.
        pattern: String,
        /// The most alternatives one pattern may expand to.
        limit: usize,
    },
}

impl fmt::Display for GlobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedClass { pattern } => {
                write!(f, "glob `{pattern}` has a `[` that is never closed")
            }
            Self::UnbalancedBrace { pattern } => {
                write!(f, "glob `{pattern}` has unbalanced `{{` and `}}`")
            }
            Self::TooLong { len, limit } => write!(
                f,
                "a glob of {len} bytes is over the limit of {limit} bytes or {MAX_GROUPS} brace groups"
            ),
            Self::TooManyAlternatives { pattern, limit } => write!(
                f,
                "glob `{pattern}` expands to more than {limit} alternatives"
            ),
        }
    }
}

impl std::error::Error for GlobError {}

/// The most patterns one glob's braces may expand to.
const MAX_ALTERNATIVES: usize = 256;

/// The longest glob pattern, in bytes.
const MAX_PATTERN_BYTES: usize = 4096;

/// The most `{…}` groups one glob may have.
const MAX_GROUPS: usize = 64;

/// One piece of a segment pattern.
#[derive(Clone, Debug)]
enum Token {
    /// Exactly this character.
    Literal(char),
    /// `?`: any one character.
    AnyChar,
    /// `*`: any run of characters, possibly empty, within one segment.
    AnyRun,
    /// `[a-z]` or `[!a-z]`: one character in (or not in) the ranges.
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Token {
    /// Whether the single character `c` satisfies this token.
    fn accepts(&self, c: char) -> bool {
        match self {
            Self::Literal(literal) => *literal == c,
            // `*` is handled by the matcher itself; asked here, it takes
            // one character like `?`.
            Self::AnyChar | Self::AnyRun => true,
            Self::Class { negated, ranges } => {
                ranges.iter().any(|(low, high)| (*low..=*high).contains(&c)) != *negated
            }
        }
    }
}

/// One path segment of a pattern.
#[derive(Clone, Debug)]
enum Segment {
    /// `**`: any number of whole segments, including none.
    AnyDepth,
    /// A pattern for exactly one segment.
    Pattern(Vec<Token>),
}

/// A compiled glob pattern over virtual paths.
///
/// `*` matches within one segment, `?` one character, `**` any number of
/// whole segments, `[a-z]`/`[!a-z]` a character class, and `{a,b}`
/// alternatives. Matching is case-sensitive, like the paths themselves.
#[derive(Clone, Debug)]
pub struct Glob {
    source: String,
    alternatives: Vec<Vec<Segment>>,
}

impl Glob {
    /// Compile `pattern`.
    ///
    /// # Errors
    ///
    /// [`GlobError`] naming the pattern when a class or brace is not
    /// closed, the pattern is too long, or the braces expand to too
    /// many alternatives. Compiling and matching take time and memory
    /// bounded by the pattern's and the path's lengths, whatever they
    /// contain.
    pub fn new(pattern: &str) -> Result<Self, GlobError> {
        let expanded = expand_braces(pattern)?;
        let mut alternatives = Vec::with_capacity(expanded.len());
        for alternative in &expanded {
            alternatives.push(parse_segments(alternative, pattern)?);
        }
        Ok(Self {
            source: pattern.to_string(),
            alternatives,
        })
    }

    /// The pattern as it was given.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.source
    }

    /// Whether the virtual `path` matches.
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        self.alternatives
            .iter()
            .any(|pattern| match_segments(pattern, &segments))
    }
}

/// The first `{…}` group of `text`: where it opens, where it closes,
/// and the top-level commas between. `None` when there is no group.
fn first_group(text: &str, whole: &str) -> Result<Option<(usize, usize, Vec<usize>)>, GlobError> {
    let unbalanced = || GlobError::UnbalancedBrace {
        pattern: whole.to_string(),
    };
    let mut open = None;
    let mut depth = 0usize;
    let mut commas = Vec::new();
    for (at, c) in text.char_indices() {
        match c {
            '{' => {
                if depth == 0 {
                    open = Some(at);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.checked_sub(1).ok_or_else(unbalanced)?;
                if depth == 0
                    && let Some(open) = open
                {
                    return Ok(Some((open, at, commas)));
                }
            }
            ',' if depth == 1 => commas.push(at),
            _ => {}
        }
    }
    if open.is_some() {
        return Err(unbalanced());
    }
    Ok(None)
}

/// Expand the `{a,b}` groups of `pattern` into every alternative. Works
/// through a list rather than by recursion, and refuses a pattern whose
/// length, number of groups or number of alternatives is over the limit,
/// so no pattern can exhaust the stack or the heap.
fn expand_braces(pattern: &str) -> Result<Vec<String>, GlobError> {
    let groups = pattern.bytes().filter(|byte| *byte == b'{').count();
    if pattern.len() > MAX_PATTERN_BYTES || groups > MAX_GROUPS {
        return Err(GlobError::TooLong {
            len: pattern.len(),
            limit: MAX_PATTERN_BYTES,
        });
    }
    let too_many = || GlobError::TooManyAlternatives {
        pattern: pattern.to_string(),
        limit: MAX_ALTERNATIVES,
    };
    let mut done = Vec::new();
    let mut work = vec![pattern.to_string()];
    while let Some(text) = work.pop() {
        let Some((open, close, mut commas)) = first_group(&text, pattern)? else {
            done.push(text);
            continue;
        };
        let prefix = text.get(..open).unwrap_or("");
        let suffix = text.get(close + 1..).unwrap_or("");
        let mut start = open + 1;
        commas.push(close);
        for end in commas {
            // Everything waiting still has at least one alternative to
            // give, so this bounds the result as well as the list.
            if work.len() + done.len() >= MAX_ALTERNATIVES {
                return Err(too_many());
            }
            let option = text.get(start..end).unwrap_or("");
            work.push(format!("{prefix}{option}{suffix}"));
            start = end + 1;
        }
    }
    Ok(done)
}

/// Split one brace-free pattern into segment patterns.
fn parse_segments(pattern: &str, whole: &str) -> Result<Vec<Segment>, GlobError> {
    let mut segments = Vec::new();
    for raw in pattern.split(['/', '\\']) {
        match raw {
            "" | "." => {}
            "**" => {
                // Two adjacent `**` mean the same as one.
                if !matches!(segments.last(), Some(Segment::AnyDepth)) {
                    segments.push(Segment::AnyDepth);
                }
            }
            other => segments.push(Segment::Pattern(parse_tokens(other, whole)?)),
        }
    }
    Ok(segments)
}

/// Compile the pattern for one segment.
fn parse_tokens(segment: &str, whole: &str) -> Result<Vec<Token>, GlobError> {
    let mut tokens = Vec::new();
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '?' => tokens.push(Token::AnyChar),
            '*' => {
                if !matches!(tokens.last(), Some(Token::AnyRun)) {
                    tokens.push(Token::AnyRun);
                }
            }
            '[' => {
                let negated = matches!(chars.peek(), Some('!' | '^'));
                if negated {
                    chars.next();
                }
                let mut ranges = Vec::new();
                let mut closed = false;
                while let Some(low) = chars.next() {
                    // A `]` straight after the opening is a literal.
                    if low == ']' && !ranges.is_empty() {
                        closed = true;
                        break;
                    }
                    let mut high = low;
                    if chars.peek() == Some(&'-') {
                        let mut ahead = chars.clone();
                        ahead.next();
                        if let Some(end) = ahead.next()
                            && end != ']'
                        {
                            high = end;
                            chars = ahead;
                        }
                    }
                    ranges.push((low.min(high), low.max(high)));
                }
                if !closed {
                    return Err(GlobError::UnclosedClass {
                        pattern: whole.to_string(),
                    });
                }
                tokens.push(Token::Class { negated, ranges });
            }
            literal => tokens.push(Token::Literal(literal)),
        }
    }
    Ok(tokens)
}

/// Match whole segments, letting `**` absorb any number of them.
///
/// One pass with a single point to fall back to — the most recent `**`
/// — which is enough because `**` can absorb anything: time is bounded
/// by pattern length times path length, with no exponential cases.
fn match_segments(pattern: &[Segment], path: &[&str]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    // After the last `**`: the pattern position that follows it, and how
    // many path segments it has absorbed so far.
    let mut fallback: Option<(usize, usize)> = None;
    while let Some(segment) = path.get(t) {
        match pattern.get(p) {
            Some(Segment::AnyDepth) => {
                fallback = Some((p + 1, t));
                p += 1;
            }
            Some(Segment::Pattern(tokens)) if match_tokens(tokens, segment) => {
                p += 1;
                t += 1;
            }
            _ => {
                let Some((after, absorbed)) = fallback else {
                    return false;
                };
                p = after;
                t = absorbed + 1;
                fallback = Some((after, absorbed + 1));
            }
        }
    }
    pattern
        .get(p..)
        .is_some_and(|rest| rest.iter().all(|s| matches!(s, Segment::AnyDepth)))
}

/// Match one segment's tokens against one segment of text, by the same
/// single-fallback method with `*` in the place of `**`.
fn match_tokens(tokens: &[Token], text: &str) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    // After the last `*`: the token that follows it, and the byte offset
    // in `text` up to which it has absorbed.
    let mut fallback: Option<(usize, usize)> = None;
    while let Some(c) = text.get(t..).and_then(|rest| rest.chars().next()) {
        match tokens.get(p) {
            Some(Token::AnyRun) => {
                fallback = Some((p + 1, t));
                p += 1;
            }
            Some(token) if token.accepts(c) => {
                p += 1;
                t += c.len_utf8();
            }
            _ => {
                let Some((after, absorbed)) = fallback else {
                    return false;
                };
                let skipped = text
                    .get(absorbed..)
                    .and_then(|rest| rest.chars().next())
                    .map_or(1, char::len_utf8);
                p = after;
                t = absorbed + skipped;
                fallback = Some((after, absorbed + skipped));
            }
        }
    }
    tokens
        .get(p..)
        .is_some_and(|rest| rest.iter().all(|token| matches!(token, Token::AnyRun)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_is_total_and_never_escapes_the_root() {
        assert_eq!(normalize("a\\b//c/./d"), "a/b/c/d");
        assert_eq!(normalize("/a/../b/"), "b");
        assert_eq!(normalize("../../etc/passwd"), "etc/passwd");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn a_path_splits_into_file_label_extension_and_parent() {
        let path = AssetPath::new("models\\robot.GLB#mesh0");
        assert_eq!(path.path(), "models/robot.GLB");
        assert_eq!(path.label(), Some("mesh0"));
        assert_eq!(path.extension(), Some("GLB"));
        assert_eq!(path.parent(), "models");
        assert_eq!(path.file_name(), "robot.GLB");
        assert_eq!(path.as_str(), "models/robot.GLB#mesh0");
        assert_eq!(path.without_label().as_str(), "models/robot.GLB");
        assert_eq!(AssetPath::new("a.txt#").label(), None);
        let compound = AssetPath::new("levels/one.scene.json#root");
        assert_eq!(
            compound.extensions().collect::<Vec<_>>(),
            ["scene.json", "json"]
        );
        assert_eq!(AssetPath::new(".hidden").extensions().count(), 0);
        assert_eq!(AssetPath::new(".hidden").extension(), None);
    }

    #[test]
    fn relative_paths_resolve_against_the_folder() {
        let path = AssetPath::new("levels/one/level.map");
        assert_eq!(path.resolve("tiles.png").as_str(), "levels/one/tiles.png");
        assert_eq!(
            path.resolve("../shared/a.png").as_str(),
            "levels/shared/a.png"
        );
        assert_eq!(path.resolve("/ui/font.ttf").as_str(), "ui/font.ttf");
        assert_eq!(path.resolve("x.glb#m").label(), Some("m"));
        let whole = path.resolve_file("../notes#1.txt");
        assert_eq!((whole.path(), whole.label()), ("levels/notes#1.txt", None));
        assert_eq!(path.resolve_file("/a#b").path(), "a#b");
    }

    #[test]
    fn globs_match_segments_depth_classes_and_alternatives() {
        let glob = Glob::new("textures/**/*.{png,jpg}").expect("pattern");
        assert!(glob.matches("textures/a.png"));
        assert!(glob.matches("textures/ui/hud/b.jpg"));
        assert!(!glob.matches("textures/a.tga"));
        assert!(!glob.matches("models/a.png"));

        let glob = Glob::new("level_?/tile[0-9][!a].bin").expect("pattern");
        assert!(glob.matches("level_3/tile7b.bin"));
        assert!(!glob.matches("level_3/tile7a.bin"));
        assert!(!glob.matches("level_30/tile7b.bin"));

        let star = Glob::new("*.txt").expect("pattern");
        assert!(star.matches("a.txt"));
        assert!(!star.matches("dir/a.txt"), "`*` stays inside one segment");
        assert!(
            Glob::new("**")
                .expect("pattern")
                .matches("any/depth/at.all")
        );
    }

    #[test]
    fn hostile_globs_are_bounded_in_stack_time_and_memory() {
        // Deep nesting and long runs of groups are refused, not recursed.
        let deep = format!("{}{}", "{".repeat(15_000), "}".repeat(15_000));
        assert!(matches!(Glob::new(&deep), Err(GlobError::TooLong { .. })));
        let many = "{a}".repeat(200);
        assert!(matches!(Glob::new(&many), Err(GlobError::TooLong { .. })));
        let wide = "{a,b}".repeat(9);
        assert!(matches!(
            Glob::new(&wide),
            Err(GlobError::TooManyAlternatives { .. })
        ));
        assert!(Glob::new(&"{a,b}".repeat(8)).is_ok());

        // Patterns that used to backtrack exponentially answer at once.
        let stars = Glob::new(&format!("{}b", "*a".repeat(40))).expect("pattern");
        assert!(!stars.matches(&"a".repeat(400)));
        assert!(stars.matches(&format!("{}b", "a".repeat(400))));
        let depths = Glob::new(&"**/x/".repeat(40)).expect("pattern");
        let long = vec!["x"; 400].join("/");
        assert!(depths.matches(&long));
        assert!(!depths.matches(&format!("{long}/y")));

        // The single fallback point still finds every match.
        let glob = Glob::new("a*b*c").expect("pattern");
        assert!(glob.matches("abbbc") && glob.matches("aXbYbZc") && !glob.matches("abb"));
        let glob = Glob::new("**/a/**/b").expect("pattern");
        assert!(glob.matches("a/b") && glob.matches("x/a/y/a/z/b") && !glob.matches("b/a"));
        let glob = Glob::new("*\u{e9}*").expect("pattern");
        assert!(glob.matches("caf\u{e9}s") && !glob.matches("cafes"));
    }

    #[test]
    fn the_path_gate_accepts_plain_paths_and_names_what_it_refuses() {
        assert_eq!(sanitize("a/b.txt").as_deref(), Ok("a/b.txt"));
        assert_eq!(sanitize("a\\b//./c d.txt").as_deref(), Ok("a/b/c d.txt"));
        assert_eq!(sanitize("console.log").as_deref(), Ok("console.log"));
        assert_eq!(sanitize("com10/lpt.txt").as_deref(), Ok("com10/lpt.txt"));
        assert_eq!(
            sanitize("\u{e9}t\u{e9}/..hidden").as_deref(),
            Ok("\u{e9}t\u{e9}/..hidden")
        );

        let refused: [(&str, PathError); 12] = [
            ("", PathError::Empty),
            ("./.", PathError::Empty),
            ("/a", PathError::Absolute),
            ("\\\\server\\share", PathError::Absolute),
            ("a/../b", PathError::Parent),
            (
                "C:/x",
                PathError::Character {
                    segment: "C:".to_string(),
                    character: ':',
                },
            ),
            (
                "a/b.txt::$DATA",
                PathError::Character {
                    segment: "b.txt::$DATA".to_string(),
                    character: ':',
                },
            ),
            (
                "a\u{0}b",
                PathError::Character {
                    segment: "a\u{0}b".to_string(),
                    character: '\u{0}',
                },
            ),
            (
                "a/b.",
                PathError::TrailingDotOrSpace {
                    segment: "b.".to_string(),
                },
            ),
            (
                "a /b",
                PathError::TrailingDotOrSpace {
                    segment: "a ".to_string(),
                },
            ),
            (
                "x/Nul.tar.gz",
                PathError::Reserved {
                    segment: "Nul.tar.gz".to_string(),
                },
            ),
            (
                "lpt\u{b9}",
                PathError::Reserved {
                    segment: "lpt\u{b9}".to_string(),
                },
            ),
        ];
        for (path, expected) in refused {
            assert_eq!(sanitize(path), Err(expected), "{path:?}");
        }
        assert!(matches!(
            sanitize(&"a/".repeat(600)),
            Err(PathError::TooLong { .. })
        ));
        assert!(matches!(
            sanitize(&"a".repeat(300)),
            Err(PathError::TooLong { len: 300 })
        ));

        // Joined to a root, a clean path stays under it and nothing else
        // gets as far as being joined.
        let root = std::path::Path::new("some").join("root");
        assert_eq!(rooted(&root, "a/b.txt"), Ok(root.join("a").join("b.txt")));
        assert_eq!(rooted(&root, ""), Err(PathError::Empty));
        assert!(rooted(&root, "C:b.txt").is_err());
        assert!(rooted(&root, "../b.txt").is_err());

        // A file name is taken whole when it is said to be one.
        let odd = AssetPath::from_file("notes#1.txt");
        assert_eq!((odd.path(), odd.label()), ("notes#1.txt", None));
        assert_eq!(odd.with_label("x").label(), Some("x"));
    }

    #[test]
    fn broken_globs_are_refused_with_the_pattern() {
        assert!(matches!(
            Glob::new("a[bc"),
            Err(GlobError::UnclosedClass { .. })
        ));
        assert!(matches!(
            Glob::new("a{b,c"),
            Err(GlobError::UnbalancedBrace { .. })
        ));
        assert!(matches!(
            Glob::new("a}b"),
            Err(GlobError::UnbalancedBrace { .. })
        ));
    }
}
