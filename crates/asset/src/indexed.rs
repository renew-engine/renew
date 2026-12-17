//! Format 2: the indexed pack, for builds with many large entries.
//!
//! The format-1 [`Pack`](crate::Pack) is read whole and borrowed. That is
//! right for a small bundle and wrong for a shipping build of several
//! gigabytes, so this format is laid out to be read in pieces:
//!
//! ```text
//! header  64 bytes   magic "RENEWPK2" | format u32 | alignment u32 | count u32 | names_len u32
//!                    | data_off u64 | data_len u64 | index_hash u64 | reserved u64 | header_hash u64
//! table   count × 56 path_hash u64 | name_off u32 | name_len u32 | offset u64 | stored_len u64
//!                    | raw_len u64 | content_hash u64 | codec u32 | reserved u32
//! names   names_len  UTF-8, one after another
//! (padding to `alignment`)
//! data    data_len   each entry's stored bytes, each starting on a multiple of `alignment`
//! ```
//!
//! - **Header + table + names are the *prefix*.** A reader fetches the 64
//!   header bytes, learns the prefix length, fetches the prefix, and from
//!   then on reads exactly one entry's byte range per lookup.
//! - **Lookup is by path hash.** The table is sorted by `(path_hash,
//!   name)`; a lookup is a binary search on the hash and a name comparison
//!   to settle collisions.
//! - **Each entry may be compressed** by a [`PackCodec`] the application
//!   supplies; `codec == 0` means stored as is.
//! - **Integrity.** `header_hash` covers the header, `index_hash` covers
//!   table and names, and each entry's `content_hash` covers its
//!   uncompressed bytes — so `index_hash` identifies the whole build. The
//!   digest is FNV-1a-64: it catches corruption, not forgery.
//! - **Deterministic.** The same named blobs, alignment and codec produce
//!   the same bytes whatever order they were inserted in.
//!
//! Like the rest of the crate this module takes bytes and returns bytes;
//! the caller does the reading.

use core::fmt;

use crate::hash::fnv1a64;
use crate::layout::MAX_NAME_BYTES;

/// The first eight bytes of a format-2 pack.
pub const INDEXED_MAGIC: [u8; 8] = *b"RENEWPK2";

/// The format number a format-2 reader accepts.
pub const INDEXED_FORMAT: u32 = 2;

/// The codec id meaning "stored without compression".
pub const CODEC_STORED: u32 = 0;

/// Bytes in the fixed header.
const HEADER_BYTES: usize = 64;
/// Bytes in one table entry.
const ENTRY_BYTES: usize = 56;
/// The largest alignment a pack may ask for (1 MiB).
const MAX_ALIGNMENT: u32 = 1 << 20;

/// A compression scheme for pack entries.
///
/// The pack records [`PackCodec::id`] beside each entry it compressed, and
/// a reader needs a codec with the same id to read that entry back.
pub trait PackCodec: Send + Sync {
    /// A non-zero identifier stored with each compressed entry — by
    /// convention four ASCII characters read as a little-endian `u32`.
    fn id(&self) -> u32;

    /// Compress `raw`, or `None` when the codec cannot or would rather
    /// not. The builder also discards a result that is not smaller.
    fn compress(&self, raw: &[u8]) -> Option<Vec<u8>>;

    /// Recover exactly `raw_len` bytes from `stored`, or `None` when the
    /// data is damaged. Neither argument is trusted: `raw_len` comes from
    /// the pack's index, so an implementation must not reserve `raw_len`
    /// bytes up front unless `stored` could really expand to that much,
    /// and must never produce more than `raw_len` bytes.
    fn decompress(&self, stored: &[u8], raw_len: usize) -> Option<Vec<u8>>;
}

/// A dependency-free run-length codec: good for sparse data (masks,
/// tables, zero-filled buffers), poor for everything else. Useful as a
/// default and as the reference for writing a real codec.
#[derive(Clone, Copy, Debug, Default)]
pub struct RleCodec;

impl RleCodec {
    /// The id recorded for entries this codec compressed (`"RLE1"`).
    pub const ID: u32 = u32::from_le_bytes(*b"RLE1");
}

impl PackCodec for RleCodec {
    fn id(&self) -> u32 {
        Self::ID
    }

    // Control byte `n`: below 128, the next `n + 1` bytes are literal;
    // otherwise the next byte repeats `n - 128 + 3` times.
    fn compress(&self, raw: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(raw.len() / 2 + 16);
        let mut literal_start = 0usize;
        let mut at = 0usize;
        let flush = |out: &mut Vec<u8>, from: usize, to: usize| {
            let mut from = from;
            while from < to {
                let take = (to - from).min(128);
                out.push(u8::try_from(take - 1).unwrap_or(127));
                out.extend_from_slice(raw.get(from..from + take).unwrap_or(&[]));
                from += take;
            }
        };
        while at < raw.len() {
            let byte = raw.get(at).copied().unwrap_or(0);
            let mut run = 1usize;
            while run < 130 && raw.get(at + run) == Some(&byte) {
                run += 1;
            }
            if run >= 3 {
                flush(&mut out, literal_start, at);
                out.push(u8::try_from(run - 3 + 128).unwrap_or(255));
                out.push(byte);
                at += run;
                literal_start = at;
            } else {
                at += run;
            }
        }
        flush(&mut out, literal_start, raw.len());
        Some(out)
    }

    fn decompress(&self, stored: &[u8], raw_len: usize) -> Option<Vec<u8>> {
        // Two stored bytes expand to at most 130, so the input bounds the
        // output: a damaged `raw_len` cannot ask for an absurd buffer.
        let mut out = Vec::with_capacity(raw_len.min(stored.len().saturating_mul(65)));
        let mut at = 0usize;
        while at < stored.len() {
            let control = usize::from(*stored.get(at)?);
            at += 1;
            if control < 128 {
                let literal = stored.get(at..at + control + 1)?;
                if out.len() + literal.len() > raw_len {
                    return None;
                }
                out.extend_from_slice(literal);
                at += control + 1;
            } else {
                let count = control - 128 + 3;
                let byte = *stored.get(at)?;
                at += 1;
                if out.len() + count > raw_len {
                    return None;
                }
                out.resize(out.len() + count, byte);
            }
        }
        (out.len() == raw_len).then_some(out)
    }
}

/// Why a format-2 pack, or one of its entries, was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedPackError {
    /// The first eight bytes are not the format-2 magic.
    NotAPack,
    /// A pack of a format number this build does not read.
    UnknownFormat {
        /// The format number the file declares.
        found: u32,
    },
    /// Fewer bytes were supplied than the header or prefix needs.
    Truncated {
        /// How many bytes are needed from the start of the pack.
        needed: u64,
        /// How many were supplied.
        len: usize,
    },
    /// The header does not hash to the value it records.
    HeaderHash,
    /// Table and names do not hash to the value the header records.
    IndexHash,
    /// The alignment is zero, not a power of two, or absurdly large.
    BadAlignment {
        /// The alignment the header declares.
        alignment: u32,
    },
    /// A count or length that cannot be represented on this target.
    TooLarge {
        /// Which quantity.
        field: &'static str,
        /// Its value.
        value: u64,
    },
    /// The names region is not UTF-8.
    NamesNotUtf8,
    /// An entry's name lies outside the names region or splits a character.
    NameOutOfRange {
        /// Position of the entry in the table.
        index: usize,
    },
    /// An entry's name is empty.
    EmptyName {
        /// Position of the entry in the table.
        index: usize,
    },
    /// An entry's name is longer than the format admits.
    NameTooLong {
        /// Position of the entry in the table.
        index: usize,
        /// The name's length in bytes.
        len: usize,
    },
    /// An entry's recorded path hash is not the hash of its name.
    PathHash {
        /// Position of the entry in the table.
        index: usize,
    },
    /// Entries are not in ascending `(path_hash, name)` order, or repeat.
    Unsorted {
        /// Position of the first entry out of order.
        index: usize,
    },
    /// An entry's bytes, or the data region itself, lie outside the pack.
    DataOutOfRange {
        /// Position of the entry in the table (0 for the region).
        index: usize,
        /// Where the bytes are claimed to start.
        offset: u64,
        /// How many bytes are claimed.
        len: u64,
    },
    /// An entry does not start on a multiple of the pack's alignment.
    Misaligned {
        /// Position of the entry in the table.
        index: usize,
        /// Where the entry starts.
        offset: u64,
    },
    /// An uncompressed entry whose stored and raw lengths differ.
    StoredLength {
        /// Position of the entry in the table.
        index: usize,
    },
    /// The data region does not end where the supplied bytes end.
    SizeMismatch {
        /// The pack size the header describes.
        declared: u64,
        /// The number of bytes supplied.
        actual: usize,
    },
    /// The bytes handed to `decode` are not the entry's stored length.
    WrongStoredLength {
        /// The entry's stored length.
        expected: u64,
        /// The number of bytes supplied.
        actual: usize,
    },
    /// The entry is compressed with a codec the reader was not given.
    MissingCodec {
        /// The entry's name.
        name: String,
        /// The id of the codec it needs.
        codec: u32,
    },
    /// The codec could not recover the entry.
    Decompress {
        /// The entry's name.
        name: String,
        /// The id of the codec that failed.
        codec: u32,
    },
    /// The entry's bytes do not hash to the recorded content hash.
    ContentHash {
        /// The entry's name.
        name: String,
    },
}

impl fmt::Display for IndexedPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAPack => write!(f, "not an indexed asset pack: the magic does not match"),
            Self::UnknownFormat { found } => write!(
                f,
                "indexed pack format {found} is not one this build reads (expects {INDEXED_FORMAT})"
            ),
            Self::Truncated { needed, len } => {
                write!(
                    f,
                    "the pack needs {needed} bytes here but only {len} were supplied"
                )
            }
            Self::HeaderHash => write!(f, "the pack header is damaged (its hash does not match)"),
            Self::IndexHash => write!(f, "the pack index is damaged (its hash does not match)"),
            Self::BadAlignment { alignment } => {
                write!(
                    f,
                    "alignment {alignment} is not a power of two up to {MAX_ALIGNMENT}"
                )
            }
            Self::TooLarge { field, value } => {
                write!(f, "`{field}` is {value}, too large for this target")
            }
            Self::NamesNotUtf8 => write!(f, "the pack's names are not UTF-8"),
            Self::NameOutOfRange { index } => {
                write!(f, "entry {index} has a name outside the names region")
            }
            Self::EmptyName { index } => write!(f, "entry {index} has an empty name"),
            Self::NameTooLong { index, len } => write!(
                f,
                "entry {index} has a {len}-byte name; the limit is {MAX_NAME_BYTES}"
            ),
            Self::PathHash { index } => {
                write!(
                    f,
                    "entry {index} records a path hash that is not its name's"
                )
            }
            Self::Unsorted { index } => {
                write!(
                    f,
                    "entry {index} is out of order or repeats the one before it"
                )
            }
            Self::DataOutOfRange { index, offset, len } => write!(
                f,
                "entry {index} claims bytes {offset}..+{len}, which is outside the data region"
            ),
            Self::Misaligned { index, offset } => {
                write!(
                    f,
                    "entry {index} starts at {offset}, off the pack's alignment"
                )
            }
            Self::StoredLength { index } => write!(
                f,
                "entry {index} is uncompressed but its stored and raw lengths differ"
            ),
            Self::SizeMismatch { declared, actual } => {
                write!(
                    f,
                    "the pack describes {declared} bytes but {actual} were supplied"
                )
            }
            Self::WrongStoredLength { expected, actual } => {
                write!(
                    f,
                    "the entry stores {expected} bytes but {actual} were supplied"
                )
            }
            Self::MissingCodec { name, codec } => write!(
                f,
                "entry `{name}` is compressed with codec {} and no such codec was supplied",
                codec_name(*codec)
            ),
            Self::Decompress { name, codec } => write!(
                f,
                "codec {} could not decompress entry `{name}`",
                codec_name(*codec)
            ),
            Self::ContentHash { name } => {
                write!(
                    f,
                    "entry `{name}` is damaged (its content hash does not match)"
                )
            }
        }
    }
}

impl core::error::Error for IndexedPackError {}

/// A codec id as its four characters when they are printable, else hex.
fn codec_name(codec: u32) -> String {
    let bytes = codec.to_le_bytes();
    if bytes.iter().all(u8::is_ascii_graphic) {
        format!("`{}`", String::from_utf8_lossy(&bytes))
    } else {
        format!("{codec:#010x}")
    }
}

/// Why a format-2 pack could not be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexedBuildError {
    /// Two inputs share a name.
    DuplicateName {
        /// The repeated name.
        name: String,
    },
    /// A name no reader would accept.
    EmptyName,
    /// A name longer than the format admits.
    NameTooLong {
        /// The name's length in bytes.
        len: usize,
    },
    /// The alignment is zero, not a power of two, or absurdly large.
    BadAlignment {
        /// The alignment asked for.
        alignment: u32,
    },
    /// The codec reports id 0, which means "stored".
    ReservedCodecId,
    /// The pack would not fit the format's own width limits.
    TooLarge {
        /// Which quantity.
        field: &'static str,
        /// Its value.
        value: u64,
    },
}

impl fmt::Display for IndexedBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateName { name } => write!(f, "two entries are named `{name}`"),
            Self::EmptyName => write!(f, "an entry has an empty name"),
            Self::NameTooLong { len } => {
                write!(f, "a {len}-byte name exceeds the limit of {MAX_NAME_BYTES}")
            }
            Self::BadAlignment { alignment } => {
                write!(
                    f,
                    "alignment {alignment} is not a power of two up to {MAX_ALIGNMENT}"
                )
            }
            Self::ReservedCodecId => write!(f, "codec id 0 is reserved for stored entries"),
            Self::TooLarge { field, value } => {
                write!(f, "`{field}` would be {value}, too large for the format")
            }
        }
    }
}

impl core::error::Error for IndexedBuildError {}

/// What the index records about one entry, worked out before any byte
/// of the pack is written.
struct Planned {
    path_hash: u64,
    name: String,
    /// Whether the entry may be compressed.
    compress: bool,
    stored_len: u64,
    raw_len: u64,
    hash: u64,
    codec: u32,
    /// Where the stored bytes start, from the beginning of the pack.
    offset: u64,
}

/// The alignment to use, or why the settings cannot form a pack.
fn checked_alignment(
    alignment: Option<u32>,
    codec: Option<&dyn PackCodec>,
) -> Result<u32, IndexedBuildError> {
    let alignment = alignment.unwrap_or(16);
    if !alignment.is_power_of_two() || alignment > MAX_ALIGNMENT {
        return Err(IndexedBuildError::BadAlignment { alignment });
    }
    if codec.is_some_and(|codec| codec.id() == CODEC_STORED) {
        return Err(IndexedBuildError::ReservedCodecId);
    }
    Ok(alignment)
}

/// A name the format can hold.
fn checked_name(name: &str) -> Result<(), IndexedBuildError> {
    if name.is_empty() {
        return Err(IndexedBuildError::EmptyName);
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(IndexedBuildError::NameTooLong { len: name.len() });
    }
    Ok(())
}

/// The first name that appears twice in `sorted`, which is ordered so
/// that equal names are neighbours.
fn first_duplicate<'n>(mut sorted: impl Iterator<Item = &'n str>) -> Option<&'n str> {
    let mut previous = sorted.next()?;
    sorted.find(|name| core::mem::replace(&mut previous, name) == *name)
}

/// The stored form of one entry: compressed when a codec is set, the
/// entry allows it, and the result is smaller; otherwise as it is.
fn encode<'r>(
    codec: Option<&dyn PackCodec>,
    compress: bool,
    raw: &'r [u8],
) -> (u32, std::borrow::Cow<'r, [u8]>) {
    let packed = match codec {
        Some(codec) if compress => codec
            .compress(raw)
            .filter(|packed| packed.len() < raw.len())
            .map(|packed| (codec.id(), packed)),
        _ => None,
    };
    match packed {
        Some((id, packed)) => (id, std::borrow::Cow::Owned(packed)),
        None => (CODEC_STORED, std::borrow::Cow::Borrowed(raw)),
    }
}

/// Give every planned entry its offset and return where the data region
/// starts and how long it is. Entries are laid out in order, each on a
/// multiple of `alignment`.
fn lay_out(planned: &mut [Planned], alignment: u32) -> Result<(u64, u64), IndexedBuildError> {
    let too_large = |field, value| IndexedBuildError::TooLarge { field, value };
    let align = u64::from(alignment);
    u32::try_from(planned.len()).map_err(|_| too_large("count", planned.len() as u64))?;
    let names_total: u64 = planned.iter().map(|plan| plan.name.len() as u64).sum();
    u32::try_from(names_total).map_err(|_| too_large("names_len", names_total))?;
    let prefix_len = HEADER_BYTES as u64 + planned.len() as u64 * ENTRY_BYTES as u64 + names_total;
    let data_off = prefix_len.next_multiple_of(align);
    let mut cursor = data_off;
    for plan in planned.iter_mut() {
        cursor = cursor
            .checked_next_multiple_of(align)
            .ok_or_else(|| too_large("data_len", cursor))?;
        plan.offset = cursor;
        cursor = cursor
            .checked_add(plan.stored_len)
            .ok_or_else(|| too_large("data_len", cursor))?;
    }
    Ok((data_off, cursor - data_off))
}

/// Header, table and names for a laid-out plan: everything that
/// precedes the data region, without the padding up to it.
fn prefix_bytes(planned: &[Planned], alignment: u32, data_off: u64, data_len: u64) -> Vec<u8> {
    let names_total: usize = planned.iter().map(|plan| plan.name.len()).sum();
    let mut index = Vec::with_capacity(planned.len() * ENTRY_BYTES + names_total);
    let mut name_at = 0u32;
    for plan in planned {
        // `lay_out` has already shown that these fit in 32 bits.
        let name_size = u32::try_from(plan.name.len()).unwrap_or(u32::MAX);
        index.extend_from_slice(&plan.path_hash.to_le_bytes());
        index.extend_from_slice(&name_at.to_le_bytes());
        index.extend_from_slice(&name_size.to_le_bytes());
        index.extend_from_slice(&plan.offset.to_le_bytes());
        index.extend_from_slice(&plan.stored_len.to_le_bytes());
        index.extend_from_slice(&plan.raw_len.to_le_bytes());
        index.extend_from_slice(&plan.hash.to_le_bytes());
        index.extend_from_slice(&plan.codec.to_le_bytes());
        index.extend_from_slice(&0u32.to_le_bytes());
        name_at = name_at.saturating_add(name_size);
    }
    for plan in planned {
        index.extend_from_slice(plan.name.as_bytes());
    }
    let count = u32::try_from(planned.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(HEADER_BYTES + index.len());
    out.extend_from_slice(&INDEXED_MAGIC);
    out.extend_from_slice(&INDEXED_FORMAT.to_le_bytes());
    out.extend_from_slice(&alignment.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&name_at.to_le_bytes());
    out.extend_from_slice(&data_off.to_le_bytes());
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&fnv1a64(&index).to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    let header_hash = fnv1a64(&out);
    out.extend_from_slice(&header_hash.to_le_bytes());
    debug_assert_eq!(out.len(), HEADER_BYTES);
    out.extend_from_slice(&index);
    out
}

/// One input to the builder.
struct Item {
    name: String,
    bytes: Vec<u8>,
    compress: bool,
}

/// Collects named blobs in memory and returns the pack as one buffer —
/// for packs that comfortably fit in memory twice over. A large build is
/// written with [`IndexedPackWriter`], which holds one entry at a time.
#[derive(Default)]
pub struct IndexedPackBuilder<'c> {
    items: Vec<Item>,
    alignment: Option<u32>,
    codec: Option<&'c dyn PackCodec>,
}

impl fmt::Debug for IndexedPackBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexedPackBuilder")
            .field("entries", &self.items.len())
            .field("alignment", &self.alignment)
            .field("codec", &self.codec.map(PackCodec::id))
            .finish()
    }
}

impl<'c> IndexedPackBuilder<'c> {
    /// An empty builder: alignment 16, no compression.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Start every entry on a multiple of `alignment` bytes (a power of
    /// two, at most 1 MiB). 4096 suits memory mapping and direct I/O; the
    /// default is 16.
    #[must_use]
    pub fn alignment(mut self, alignment: u32) -> Self {
        self.alignment = Some(alignment);
        self
    }

    /// Compress entries with `codec` where that makes them smaller.
    #[must_use]
    pub fn codec(mut self, codec: &'c dyn PackCodec) -> Self {
        self.codec = Some(codec);
        self
    }

    /// How many entries have been added.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether nothing has been added yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Add one named blob, compressed when a codec is set and it helps.
    ///
    /// # Errors
    ///
    /// [`IndexedBuildError::EmptyName`] or
    /// [`IndexedBuildError::NameTooLong`]. Duplicate names are reported by
    /// [`IndexedPackBuilder::finish`].
    pub fn insert(&mut self, name: &str, bytes: &[u8]) -> Result<(), IndexedBuildError> {
        self.insert_owned(name, bytes.to_vec())
    }

    /// [`IndexedPackBuilder::insert`] for a caller that already owns the
    /// bytes: they are kept, not copied.
    ///
    /// # Errors
    ///
    /// As [`IndexedPackBuilder::insert`].
    pub fn insert_owned(&mut self, name: &str, bytes: Vec<u8>) -> Result<(), IndexedBuildError> {
        self.push(name, bytes, true)
    }

    /// Add one named blob that is never compressed — for content that is
    /// already compressed, or that must be readable in place.
    ///
    /// # Errors
    ///
    /// As [`IndexedPackBuilder::insert`].
    pub fn insert_stored(&mut self, name: &str, bytes: &[u8]) -> Result<(), IndexedBuildError> {
        self.push(name, bytes.to_vec(), false)
    }

    /// [`IndexedPackBuilder::insert_stored`] for bytes the caller owns.
    ///
    /// # Errors
    ///
    /// As [`IndexedPackBuilder::insert`].
    pub fn insert_stored_owned(
        &mut self,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<(), IndexedBuildError> {
        self.push(name, bytes, false)
    }

    /// Validate a name and keep the blob.
    fn push(
        &mut self,
        name: &str,
        bytes: Vec<u8>,
        compress: bool,
    ) -> Result<(), IndexedBuildError> {
        checked_name(name)?;
        self.items.push(Item {
            name: name.to_string(),
            bytes,
            compress,
        });
        Ok(())
    }

    /// Serialise the pack. Besides the inputs, the result is the only
    /// large allocation: each blob is replaced by its stored form as it
    /// is encoded and released as it is written.
    ///
    /// # Errors
    ///
    /// [`IndexedBuildError::DuplicateName`] when two entries share a name,
    /// [`IndexedBuildError::BadAlignment`], or
    /// [`IndexedBuildError::TooLarge`] when a width limit is exceeded.
    pub fn finish(self) -> Result<Vec<u8>, IndexedBuildError> {
        let alignment = checked_alignment(self.alignment, self.codec)?;

        // Sorting is the determinism mechanism, as in format 1.
        let mut items: Vec<(u64, Item)> = self
            .items
            .into_iter()
            .map(|item| (fnv1a64(item.name.as_bytes()), item))
            .collect();
        items.sort_by(|left, right| (left.0, &left.1.name).cmp(&(right.0, &right.1.name)));
        if let Some(name) = first_duplicate(items.iter().map(|(_, item)| item.name.as_str())) {
            return Err(IndexedBuildError::DuplicateName {
                name: name.to_string(),
            });
        }

        let mut planned = Vec::with_capacity(items.len());
        let mut stored: Vec<Vec<u8>> = Vec::with_capacity(items.len());
        for (path_hash, item) in items {
            let hash = fnv1a64(&item.bytes);
            let raw_len = item.bytes.len() as u64;
            let (codec, bytes) = match encode(self.codec, item.compress, &item.bytes) {
                (codec, std::borrow::Cow::Owned(packed)) => (codec, packed),
                (codec, std::borrow::Cow::Borrowed(_)) => (codec, item.bytes),
            };
            planned.push(Planned {
                path_hash,
                name: item.name,
                compress: item.compress,
                stored_len: bytes.len() as u64,
                raw_len,
                hash,
                codec,
                offset: 0,
            });
            stored.push(bytes);
        }
        let (data_off, data_len) = lay_out(&mut planned, alignment)?;
        let total = data_off + data_len;
        let fit = |value: u64| {
            usize::try_from(value).map_err(|_| IndexedBuildError::TooLarge {
                field: "total size",
                value,
            })
        };
        let mut out = Vec::with_capacity(fit(total)?);
        out.extend_from_slice(&prefix_bytes(&planned, alignment, data_off, data_len));
        for (plan, bytes) in planned.iter().zip(stored) {
            // Zero padding up to the entry's aligned start.
            out.resize(fit(plan.offset)?, 0);
            out.extend_from_slice(&bytes);
        }
        out.resize(fit(total)?, 0);
        Ok(out)
    }
}

/// Why a pack could not be written through [`IndexedPackWriter`].
#[derive(Debug)]
pub enum PackWriteError<E> {
    /// The names or settings cannot form a pack.
    Build(IndexedBuildError),
    /// Reading an entry, or writing to the sink, failed.
    Io(E),
    /// An entry's content was not the same both times it was read, so
    /// what was written is not a valid pack.
    Changed {
        /// The entry that changed.
        name: String,
    },
}

impl<E: fmt::Display> fmt::Display for PackWriteError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Build(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Changed { name } => {
                write!(f, "entry `{name}` changed while the pack was being written")
            }
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for PackWriteError<E> {}

impl<E> From<IndexedBuildError> for PackWriteError<E> {
    fn from(error: IndexedBuildError) -> Self {
        Self::Build(error)
    }
}

/// Writes a format-2 pack of any size while holding one entry at a time.
///
/// The writer is given names only. [`IndexedPackWriter::write`] then asks
/// for each entry's bytes twice — once to measure and hash it, so that
/// the index can be written first, and once to write it — and passes the
/// pack to a sink front to back. Memory use is the index plus the
/// largest single entry (and its compressed form), however large the
/// pack; the price is that every entry is read and compressed twice.
/// The output is byte-identical to [`IndexedPackBuilder::finish`] for the
/// same entries.
#[derive(Default)]
pub struct IndexedPackWriter<'c> {
    names: Vec<(String, bool)>,
    alignment: Option<u32>,
    codec: Option<&'c dyn PackCodec>,
}

impl fmt::Debug for IndexedPackWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexedPackWriter")
            .field("entries", &self.names.len())
            .field("alignment", &self.alignment)
            .field("codec", &self.codec.map(PackCodec::id))
            .finish()
    }
}

impl<'c> IndexedPackWriter<'c> {
    /// An empty writer: alignment 16, no compression.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Start every entry on a multiple of `alignment` bytes (a power of
    /// two, at most 1 MiB).
    #[must_use]
    pub fn alignment(mut self, alignment: u32) -> Self {
        self.alignment = Some(alignment);
        self
    }

    /// Compress entries with `codec` where that makes them smaller. The
    /// codec must give the same output for the same input every time.
    #[must_use]
    pub fn codec(mut self, codec: &'c dyn PackCodec) -> Self {
        self.codec = Some(codec);
        self
    }

    /// How many entries have been named.
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether no entry has been named yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Name an entry that is compressed when a codec is set and it helps.
    ///
    /// # Errors
    ///
    /// [`IndexedBuildError::EmptyName`] or
    /// [`IndexedBuildError::NameTooLong`].
    pub fn add(&mut self, name: &str) -> Result<(), IndexedBuildError> {
        checked_name(name)?;
        self.names.push((name.to_string(), true));
        Ok(())
    }

    /// Name an entry that is never compressed.
    ///
    /// # Errors
    ///
    /// As [`IndexedPackWriter::add`].
    pub fn add_stored(&mut self, name: &str) -> Result<(), IndexedBuildError> {
        checked_name(name)?;
        self.names.push((name.to_string(), false));
        Ok(())
    }

    /// Write the pack. `read` returns the bytes of the entry with the
    /// given name and is called twice per entry; `sink` receives the
    /// pack in order, in pieces. Returns the number of bytes written.
    ///
    /// # Errors
    ///
    /// [`PackWriteError::Build`] for duplicate names or bad settings
    /// (before anything is written), [`PackWriteError::Io`] with whatever
    /// `read` or `sink` returned, and [`PackWriteError::Changed`] when an
    /// entry differed between its two reads. After an error once writing
    /// has begun, what the sink received is not a pack.
    pub fn write<E>(
        self,
        mut read: impl FnMut(&str) -> Result<Vec<u8>, E>,
        mut sink: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<u64, PackWriteError<E>> {
        let alignment = checked_alignment(self.alignment, self.codec)?;
        let mut planned: Vec<Planned> = self
            .names
            .into_iter()
            .map(|(name, compress)| Planned {
                path_hash: fnv1a64(name.as_bytes()),
                name,
                compress,
                stored_len: 0,
                raw_len: 0,
                hash: 0,
                codec: CODEC_STORED,
                offset: 0,
            })
            .collect();
        planned.sort_by(|left, right| {
            (left.path_hash, &left.name).cmp(&(right.path_hash, &right.name))
        });
        if let Some(name) = first_duplicate(planned.iter().map(|plan| plan.name.as_str())) {
            return Err(PackWriteError::Build(IndexedBuildError::DuplicateName {
                name: name.to_string(),
            }));
        }

        // First pass: measure and hash, one entry at a time.
        for plan in &mut planned {
            let raw = read(&plan.name).map_err(PackWriteError::Io)?;
            let (codec, stored) = encode(self.codec, plan.compress, &raw);
            plan.codec = codec;
            plan.stored_len = stored.len() as u64;
            plan.raw_len = raw.len() as u64;
            plan.hash = fnv1a64(&raw);
        }
        let (data_off, data_len) = lay_out(&mut planned, alignment)?;

        // Second pass: the index, then each entry at its offset.
        let prefix = prefix_bytes(&planned, alignment, data_off, data_len);
        sink(&prefix).map_err(PackWriteError::Io)?;
        let mut written = prefix.len() as u64;
        let pad_to =
            |target: u64, written: &mut u64, sink: &mut dyn FnMut(&[u8]) -> Result<(), E>| {
                const ZEROS: [u8; 4096] = [0; 4096];
                while *written < target {
                    let gap = usize::try_from(target - *written)
                        .map_or(ZEROS.len(), |gap| gap.min(ZEROS.len()));
                    sink(ZEROS.get(..gap).unwrap_or(&ZEROS))?;
                    *written += gap as u64;
                }
                Ok::<(), E>(())
            };
        for plan in &planned {
            let raw = read(&plan.name).map_err(PackWriteError::Io)?;
            let (codec, stored) = encode(self.codec, plan.compress, &raw);
            let same = codec == plan.codec
                && stored.len() as u64 == plan.stored_len
                && raw.len() as u64 == plan.raw_len
                && fnv1a64(&raw) == plan.hash;
            if !same {
                return Err(PackWriteError::Changed {
                    name: plan.name.clone(),
                });
            }
            pad_to(plan.offset, &mut written, &mut sink).map_err(PackWriteError::Io)?;
            sink(&stored).map_err(PackWriteError::Io)?;
            written += plan.stored_len;
        }
        pad_to(data_off + data_len, &mut written, &mut sink).map_err(PackWriteError::Io)?;
        Ok(written)
    }
}

/// One entry of a format-2 pack's index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexedEntry {
    /// FNV-1a-64 of the entry's name.
    pub path_hash: u64,
    /// Where the stored bytes start, from the beginning of the pack.
    pub offset: u64,
    /// How many bytes are stored (after compression, if any).
    pub stored_len: u64,
    /// How many bytes the entry holds once decoded.
    pub raw_len: u64,
    /// FNV-1a-64 of the decoded bytes.
    pub hash: u64,
    /// The codec the stored bytes were compressed with; 0 = stored as is.
    pub codec: u32,
    name_off: u32,
    name_len: u32,
}

/// The validated index of a format-2 pack: everything needed to find and
/// decode any entry, without the entries themselves.
#[derive(Clone, Debug)]
pub struct IndexedPack {
    entries: Vec<IndexedEntry>,
    names: String,
    alignment: u32,
    data_off: u64,
    data_len: u64,
    index_hash: u64,
}

/// The header's fields, validated.
struct Header {
    alignment: u32,
    count: u32,
    names_len: u32,
    data_off: u64,
    data_len: u64,
    index_hash: u64,
    prefix_len: u64,
}

/// Read a little-endian `u32` at `offset`.
fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

/// Read a little-endian `u64` at `offset`.
fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes(slice.try_into().ok()?))
}

/// Validate the fixed header.
fn parse_header(bytes: &[u8]) -> Result<Header, IndexedPackError> {
    let short = || IndexedPackError::Truncated {
        needed: HEADER_BYTES as u64,
        len: bytes.len(),
    };
    let header = bytes.get(..HEADER_BYTES).ok_or_else(short)?;
    if header.get(..8) != Some(&INDEXED_MAGIC[..]) {
        return Err(IndexedPackError::NotAPack);
    }
    let format = u32_at(header, 8).ok_or_else(short)?;
    if format != INDEXED_FORMAT {
        return Err(IndexedPackError::UnknownFormat { found: format });
    }
    let recorded = u64_at(header, 56).ok_or_else(short)?;
    if header.get(..56).map(fnv1a64) != Some(recorded) {
        return Err(IndexedPackError::HeaderHash);
    }
    let alignment = u32_at(header, 12).ok_or_else(short)?;
    if !alignment.is_power_of_two() || alignment > MAX_ALIGNMENT {
        return Err(IndexedPackError::BadAlignment { alignment });
    }
    let count = u32_at(header, 16).ok_or_else(short)?;
    let names_len = u32_at(header, 20).ok_or_else(short)?;
    let data_off = u64_at(header, 24).ok_or_else(short)?;
    let data_len = u64_at(header, 32).ok_or_else(short)?;
    let index_hash = u64_at(header, 40).ok_or_else(short)?;
    // Cannot overflow: two 32-bit quantities scaled by small constants.
    let prefix_len =
        HEADER_BYTES as u64 + u64::from(count) * ENTRY_BYTES as u64 + u64::from(names_len);
    if data_off < prefix_len || !data_off.is_multiple_of(u64::from(alignment)) {
        return Err(IndexedPackError::DataOutOfRange {
            index: 0,
            offset: data_off,
            len: data_len,
        });
    }
    if data_off.checked_add(data_len).is_none() {
        return Err(IndexedPackError::TooLarge {
            field: "data_len",
            value: data_len,
        });
    }
    Ok(Header {
        alignment,
        count,
        names_len,
        data_off,
        data_len,
        index_hash,
        prefix_len,
    })
}

impl IndexedPack {
    /// How many bytes the fixed header occupies: read this many first.
    pub const HEADER_BYTES: usize = HEADER_BYTES;

    /// Whether `bytes` start with the format-2 magic.
    #[must_use]
    pub fn is_indexed(bytes: &[u8]) -> bool {
        bytes.get(..8) == Some(&INDEXED_MAGIC[..])
    }

    /// From the header alone, how many bytes from the start of the pack
    /// hold header, table and names — the amount to read next.
    ///
    /// # Errors
    ///
    /// An [`IndexedPackError`] when `header` is not a valid format-2
    /// header.
    pub fn prefix_len(header: &[u8]) -> Result<usize, IndexedPackError> {
        let parsed = parse_header(header)?;
        usize::try_from(parsed.prefix_len).map_err(|_| IndexedPackError::TooLarge {
            field: "index size",
            value: parsed.prefix_len,
        })
    }

    /// Validate a pack's prefix (at least [`IndexedPack::prefix_len`]
    /// bytes from the start of the pack) and build its index. The data
    /// region does not need to be present.
    ///
    /// # Errors
    ///
    /// An [`IndexedPackError`] naming exactly what was wrong.
    pub fn parse_prefix(prefix: &[u8]) -> Result<Self, IndexedPackError> {
        let header = parse_header(prefix)?;
        let too_large = |field, value| IndexedPackError::TooLarge { field, value };
        let prefix_len = usize::try_from(header.prefix_len)
            .map_err(|_| too_large("index size", header.prefix_len))?;
        let truncated = || IndexedPackError::Truncated {
            needed: header.prefix_len,
            len: prefix.len(),
        };
        let index = prefix.get(HEADER_BYTES..prefix_len).ok_or_else(truncated)?;
        if fnv1a64(index) != header.index_hash {
            return Err(IndexedPackError::IndexHash);
        }
        let table_len = header.count as usize * ENTRY_BYTES;
        let table = index.get(..table_len).ok_or_else(truncated)?;
        let names = index.get(table_len..).ok_or_else(truncated)?;
        debug_assert_eq!(names.len(), header.names_len as usize);
        let names = core::str::from_utf8(names).map_err(|_| IndexedPackError::NamesNotUtf8)?;
        let data_end = header.data_off + header.data_len;

        let mut entries: Vec<IndexedEntry> = Vec::with_capacity(header.count as usize);
        for (index, raw) in table.as_chunks::<ENTRY_BYTES>().0.iter().enumerate() {
            let field = || IndexedPackError::NameOutOfRange { index };
            let entry = IndexedEntry {
                path_hash: u64_at(raw, 0).ok_or_else(field)?,
                name_off: u32_at(raw, 8).ok_or_else(field)?,
                name_len: u32_at(raw, 12).ok_or_else(field)?,
                offset: u64_at(raw, 16).ok_or_else(field)?,
                stored_len: u64_at(raw, 24).ok_or_else(field)?,
                raw_len: u64_at(raw, 32).ok_or_else(field)?,
                hash: u64_at(raw, 40).ok_or_else(field)?,
                codec: u32_at(raw, 48).ok_or_else(field)?,
            };
            if entry.name_len == 0 {
                return Err(IndexedPackError::EmptyName { index });
            }
            if entry.name_len as usize > MAX_NAME_BYTES {
                return Err(IndexedPackError::NameTooLong {
                    index,
                    len: entry.name_len as usize,
                });
            }
            let name = name_of(names, &entry).ok_or_else(field)?;
            if fnv1a64(name.as_bytes()) != entry.path_hash {
                return Err(IndexedPackError::PathHash { index });
            }
            if let Some(previous) = entries.last() {
                let before = name_of(names, previous).unwrap_or("");
                if (previous.path_hash, before) >= (entry.path_hash, name) {
                    return Err(IndexedPackError::Unsorted { index });
                }
            }
            let end = entry.offset.checked_add(entry.stored_len);
            if entry.offset < header.data_off || end.is_none_or(|end| end > data_end) {
                return Err(IndexedPackError::DataOutOfRange {
                    index,
                    offset: entry.offset,
                    len: entry.stored_len,
                });
            }
            if !entry.offset.is_multiple_of(u64::from(header.alignment)) {
                return Err(IndexedPackError::Misaligned {
                    index,
                    offset: entry.offset,
                });
            }
            if entry.codec == CODEC_STORED && entry.stored_len != entry.raw_len {
                return Err(IndexedPackError::StoredLength { index });
            }
            entries.push(entry);
        }

        Ok(Self {
            entries,
            names: names.to_string(),
            alignment: header.alignment,
            data_off: header.data_off,
            data_len: header.data_len,
            index_hash: header.index_hash,
        })
    }

    /// Validate a whole pack held in memory and build its index. Beyond
    /// [`IndexedPack::parse_prefix`], the bytes must end exactly where the
    /// data region ends.
    ///
    /// # Errors
    ///
    /// An [`IndexedPackError`] naming exactly what was wrong.
    pub fn parse(bytes: &[u8]) -> Result<Self, IndexedPackError> {
        let pack = Self::parse_prefix(bytes)?;
        if pack.total_len() != bytes.len() as u64 {
            return Err(IndexedPackError::SizeMismatch {
                declared: pack.total_len(),
                actual: bytes.len(),
            });
        }
        Ok(pack)
    }

    /// How many entries the pack holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the pack holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The alignment every entry starts on, in bytes.
    #[must_use]
    pub fn alignment(&self) -> u32 {
        self.alignment
    }

    /// The size of the whole pack file in bytes.
    #[must_use]
    pub fn total_len(&self) -> u64 {
        self.data_off + self.data_len
    }

    /// The hash of table and names. Because the table holds every entry's
    /// content hash, this identifies the whole build.
    #[must_use]
    pub fn index_hash(&self) -> u64 {
        self.index_hash
    }

    /// Every entry, in `(path_hash, name)` order.
    #[must_use]
    pub fn entries(&self) -> &[IndexedEntry] {
        &self.entries
    }

    /// The name of `entry`, which must come from this pack.
    #[must_use]
    pub fn name(&self, entry: &IndexedEntry) -> &str {
        name_of(&self.names, entry).unwrap_or("")
    }

    /// Every entry's name, in table order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| self.name(entry))
    }

    /// Find an entry by name: a binary search on the path hash.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&IndexedEntry> {
        let hash = fnv1a64(name.as_bytes());
        let first = self.entries.partition_point(|entry| entry.path_hash < hash);
        self.entries
            .get(first..)?
            .iter()
            .take_while(|entry| entry.path_hash == hash)
            .find(|entry| self.name(entry) == name)
    }

    /// Turn the stored bytes of `entry` (exactly `entry.stored_len` bytes
    /// read from `entry.offset`) into its content. `codec` must be the
    /// codec whose id is `entry.codec` when the entry is compressed. With
    /// `verify`, the result is checked against the recorded content hash.
    ///
    /// # Errors
    ///
    /// [`IndexedPackError::WrongStoredLength`],
    /// [`IndexedPackError::MissingCodec`],
    /// [`IndexedPackError::Decompress`] or
    /// [`IndexedPackError::ContentHash`], each naming the entry.
    pub fn decode(
        &self,
        entry: &IndexedEntry,
        stored: &[u8],
        codec: Option<&dyn PackCodec>,
        verify: bool,
    ) -> Result<Vec<u8>, IndexedPackError> {
        if entry.codec == CODEC_STORED {
            self.decode_owned(entry, stored.to_vec(), codec, verify)
        } else {
            let raw = self.decompress(entry, stored, codec)?;
            self.verified(entry, raw, verify)
        }
    }

    /// [`IndexedPack::decode`] for a caller that owns the stored bytes:
    /// an uncompressed entry is handed back as it is, without a copy.
    ///
    /// # Errors
    ///
    /// As [`IndexedPack::decode`].
    pub fn decode_owned(
        &self,
        entry: &IndexedEntry,
        stored: Vec<u8>,
        codec: Option<&dyn PackCodec>,
        verify: bool,
    ) -> Result<Vec<u8>, IndexedPackError> {
        let raw = if entry.codec == CODEC_STORED {
            if stored.len() as u64 != entry.stored_len {
                return Err(IndexedPackError::WrongStoredLength {
                    expected: entry.stored_len,
                    actual: stored.len(),
                });
            }
            stored
        } else {
            self.decompress(entry, &stored, codec)?
        };
        self.verified(entry, raw, verify)
    }

    /// Run a compressed entry's stored bytes through its codec.
    fn decompress(
        &self,
        entry: &IndexedEntry,
        stored: &[u8],
        codec: Option<&dyn PackCodec>,
    ) -> Result<Vec<u8>, IndexedPackError> {
        if stored.len() as u64 != entry.stored_len {
            return Err(IndexedPackError::WrongStoredLength {
                expected: entry.stored_len,
                actual: stored.len(),
            });
        }
        let name = || self.name(entry).to_string();
        let codec = codec
            .filter(|codec| codec.id() == entry.codec)
            .ok_or_else(|| IndexedPackError::MissingCodec {
                name: name(),
                codec: entry.codec,
            })?;
        let raw_len = usize::try_from(entry.raw_len).map_err(|_| IndexedPackError::TooLarge {
            field: "raw_len",
            value: entry.raw_len,
        })?;
        codec
            .decompress(stored, raw_len)
            .filter(|raw| raw.len() == raw_len)
            .ok_or_else(|| IndexedPackError::Decompress {
                name: name(),
                codec: entry.codec,
            })
    }

    /// `raw` if it matches the entry's content hash, or `verify` is off.
    fn verified(
        &self,
        entry: &IndexedEntry,
        raw: Vec<u8>,
        verify: bool,
    ) -> Result<Vec<u8>, IndexedPackError> {
        if verify && fnv1a64(&raw) != entry.hash {
            return Err(IndexedPackError::ContentHash {
                name: self.name(entry).to_string(),
            });
        }
        Ok(raw)
    }

    /// Check every entry of a whole pack held in memory, returning the
    /// names of those that cannot be decoded or do not match their hash.
    /// This touches every byte: a tool's job, not a runtime load's.
    #[must_use]
    pub fn damaged<'a>(&'a self, bytes: &[u8], codecs: &[&dyn PackCodec]) -> Vec<&'a str> {
        self.entries
            .iter()
            .filter(|entry| {
                let stored = usize::try_from(entry.offset)
                    .ok()
                    .zip(usize::try_from(entry.stored_len).ok())
                    .and_then(|(start, len)| bytes.get(start..start.checked_add(len)?));
                let codec = codecs
                    .iter()
                    .copied()
                    .find(|codec| codec.id() == entry.codec);
                stored.is_none_or(|stored| self.decode(entry, stored, codec, true).is_err())
            })
            .map(|entry| self.name(entry))
            .collect()
    }
}

/// Slice an entry's name out of the names blob.
fn name_of<'n>(names: &'n str, entry: &IndexedEntry) -> Option<&'n str> {
    let start = entry.name_off as usize;
    names.get(start..start.checked_add(entry.name_len as usize)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stored bytes of `entry` inside a whole pack.
    fn stored_of<'a>(bytes: &'a [u8], entry: &IndexedEntry) -> &'a [u8] {
        let start = usize::try_from(entry.offset).expect("offset");
        let len = usize::try_from(entry.stored_len).expect("length");
        &bytes[start..start + len]
    }

    /// Recompute the index and header hashes after a field was edited.
    fn reseal(bytes: &mut [u8]) {
        let field = |bytes: &[u8], at: usize| {
            u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize
        };
        let prefix = field(bytes, 16)
            .checked_mul(ENTRY_BYTES)
            .and_then(|table| table.checked_add(field(bytes, 20)))
            .and_then(|index| index.checked_add(HEADER_BYTES));
        if let Some(index) = prefix.and_then(|prefix| bytes.get(HEADER_BYTES..prefix)) {
            let hash = fnv1a64(index);
            bytes[40..48].copy_from_slice(&hash.to_le_bytes());
        }
        let hash = fnv1a64(&bytes[..56]);
        bytes[56..64].copy_from_slice(&hash.to_le_bytes());
    }

    fn sample(codec: Option<&dyn PackCodec>, alignment: u32) -> Vec<u8> {
        let mut builder = IndexedPackBuilder::new().alignment(alignment);
        if let Some(codec) = codec {
            builder = builder.codec(codec);
        }
        builder
            .insert("text/readme.txt", b"hello pack")
            .expect("insert");
        builder
            .insert("mask/zero.bin", &[0u8; 5000])
            .expect("insert");
        builder.insert("empty", b"").expect("insert");
        builder
            .insert_stored("raw/kept.bin", &[7u8; 300])
            .expect("insert");
        builder.finish().expect("finish")
    }

    #[test]
    fn a_pack_round_trips_with_and_without_a_codec() {
        for codec in [None, Some(&RleCodec as &dyn PackCodec)] {
            let bytes = sample(codec, 64);
            let pack = IndexedPack::parse(&bytes).expect("parse");
            assert_eq!(pack.len(), 4);
            assert_eq!(pack.alignment(), 64);
            let read = |name: &str| {
                let entry = pack.find(name).expect("entry");
                assert_eq!(entry.offset % 64, 0, "{name} is aligned");
                pack.decode(entry, stored_of(&bytes, entry), codec, true)
                    .expect("decode")
            };
            assert_eq!(read("text/readme.txt"), b"hello pack");
            assert_eq!(read("mask/zero.bin"), vec![0u8; 5000]);
            assert_eq!(read("empty"), b"");
            assert_eq!(read("raw/kept.bin"), vec![7u8; 300]);
            assert!(pack.find("missing").is_none());
            let codecs: Vec<&dyn PackCodec> = codec.into_iter().collect();
            assert_eq!(pack.damaged(&bytes, &codecs), Vec::<&str>::new());
        }
        let packed = IndexedPack::parse(&sample(Some(&RleCodec), 16)).expect("parse");
        let zero = packed.find("mask/zero.bin").expect("entry");
        assert_eq!(zero.codec, RleCodec::ID);
        assert!(zero.stored_len < 200, "runs of zeros compress");
        assert_eq!(
            packed.find("raw/kept.bin").expect("entry").codec,
            CODEC_STORED
        );
    }

    #[test]
    fn insertion_order_does_not_change_the_bytes() {
        let build = |names: &[&str]| {
            let mut builder = IndexedPackBuilder::new().codec(&RleCodec);
            for name in names {
                builder.insert(name, name.as_bytes()).expect("insert");
            }
            builder.finish().expect("finish")
        };
        assert_eq!(build(&["a", "b/c", "d"]), build(&["d", "a", "b/c"]));
    }

    #[test]
    fn the_prefix_alone_is_enough_to_find_an_entry() {
        let bytes = sample(None, 4096);
        let prefix_len = IndexedPack::prefix_len(&bytes[..IndexedPack::HEADER_BYTES]).expect("len");
        let pack = IndexedPack::parse_prefix(&bytes[..prefix_len]).expect("parse");
        assert_eq!(pack.total_len(), bytes.len() as u64);
        let entry = pack.find("text/readme.txt").expect("entry");
        assert_eq!(entry.offset % 4096, 0);
        let stored = stored_of(&bytes, entry);
        assert_eq!(
            pack.decode(entry, stored, None, true).expect("decode"),
            b"hello pack"
        );
    }

    #[test]
    fn damage_and_misuse_are_refused_by_name() {
        let bytes = sample(Some(&RleCodec), 16);
        let pack = IndexedPack::parse(&bytes).expect("parse");

        // A flipped index byte fails the index hash; a flipped header byte
        // the header hash; a truncated or extended file the size check.
        let mut bad = bytes.clone();
        bad[IndexedPack::HEADER_BYTES + 3] ^= 0x40;
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::IndexHash
        );
        let mut bad = bytes.clone();
        bad[13] ^= 1;
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::HeaderHash
        );
        assert!(matches!(
            IndexedPack::parse(&bytes[..bytes.len() - 1]),
            Err(IndexedPackError::SizeMismatch { .. })
        ));
        assert_eq!(
            IndexedPack::parse(b"RENEWPK\0....").unwrap_err(),
            IndexedPackError::Truncated {
                needed: 64,
                len: 12
            }
        );

        // A flipped data byte is caught by the entry's content hash.
        let entry = pack.find("text/readme.txt").expect("entry");
        let mut stored = stored_of(&bytes, entry).to_vec();
        stored[0] ^= 1;
        assert!(matches!(
            pack.decode(entry, &stored, None, true),
            Err(IndexedPackError::ContentHash { name }) if name == "text/readme.txt"
        ));

        // A compressed entry without its codec names the entry.
        let zero = pack.find("mask/zero.bin").expect("entry");
        let stored = stored_of(&bytes, zero);
        assert!(matches!(
            pack.decode(zero, stored, None, true),
            Err(IndexedPackError::MissingCodec { name, .. }) if name == "mask/zero.bin"
        ));
        assert_eq!(pack.damaged(&bytes, &[]), vec!["mask/zero.bin"]);
    }

    /// The hashes stop accidental damage, not a hostile file: whoever
    /// writes the bytes can write matching hashes. So every field is
    /// corrupted in turn *and the hashes recomputed*, and the reader must
    /// answer — refuse, or return an index that is safe to use — without
    /// panicking or reading out of bounds.
    #[test]
    fn a_sealed_but_hostile_index_is_answered_never_trusted() {
        let good = sample(Some(&RleCodec), 16);
        let prefix = IndexedPack::prefix_len(&good).expect("prefix");
        let (mut accepted, mut refused) = (0, 0);
        for at in 8..prefix {
            for mask in [0x01u8, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[at] ^= mask;
                reseal(&mut bad);
                match IndexedPack::parse(&bad) {
                    Err(_) => refused += 1,
                    Ok(pack) => {
                        accepted += 1;
                        // Whatever was accepted must be usable safely.
                        let _ = pack.damaged(&bad, &[&RleCodec]);
                        for name in pack.names() {
                            assert!(pack.find(name).is_some(), "{name} is listed but not found");
                        }
                    }
                }
            }
        }
        assert!(refused > accepted, "{refused} refused, {accepted} accepted");
        // Harmless changes exist (a content hash, a reserved field), so
        // some mutants are accepted; none may be accepted with an entry
        // pointing outside the file.
        assert!(accepted > 0);
    }

    /// The streaming writer produces the same bytes as the in-memory
    /// builder while never holding more than one entry.
    #[test]
    fn the_streaming_writer_matches_the_builder_one_entry_at_a_time() {
        let entries: Vec<(&str, Vec<u8>, bool)> = vec![
            ("text/readme.txt", b"hello pack".to_vec(), true),
            ("mask/zero.bin", vec![0u8; 5000], true),
            ("empty", Vec::new(), true),
            ("raw/kept.bin", vec![7u8; 300], false),
        ];
        for (codec, alignment) in [(None, 16), (Some(&RleCodec as &dyn PackCodec), 4096)] {
            let mut builder = IndexedPackBuilder::new().alignment(alignment);
            let mut writer = IndexedPackWriter::new().alignment(alignment);
            if let Some(codec) = codec {
                builder = builder.codec(codec);
                writer = writer.codec(codec);
            }
            for (name, bytes, compress) in &entries {
                if *compress {
                    builder.insert(name, bytes).expect("insert");
                    writer.add(name).expect("add");
                } else {
                    builder.insert_stored(name, bytes).expect("insert");
                    writer.add_stored(name).expect("add");
                }
            }
            let expected = builder.finish().expect("finish");

            let mut out = Vec::new();
            let mut reads = 0;
            let written = writer
                .write(
                    |name| {
                        reads += 1;
                        entries
                            .iter()
                            .find(|(known, _, _)| *known == name)
                            .map(|(_, bytes, _)| bytes.clone())
                            .ok_or("no such entry")
                    },
                    |piece| {
                        out.extend_from_slice(piece);
                        Ok(())
                    },
                )
                .expect("write");
            assert_eq!(out, expected);
            assert_eq!(written, expected.len() as u64);
            assert_eq!(reads, entries.len() * 2);
            assert_eq!(
                IndexedPack::parse(&out)
                    .expect("parse")
                    .damaged(&out, &[&RleCodec]),
                Vec::<&str>::new()
            );
        }
    }

    #[test]
    fn the_streaming_writer_reports_bad_input_and_changing_entries() {
        let mut writer = IndexedPackWriter::new();
        writer.add("same").expect("add");
        writer.add("same").expect("add");
        let nothing = |_: &[u8]| Ok::<(), &str>(());
        assert!(matches!(
            writer.write(|_| Ok(vec![1]), nothing),
            Err(PackWriteError::Build(
                IndexedBuildError::DuplicateName { .. }
            ))
        ));
        let mut one = IndexedPackWriter::new();
        one.add("only").expect("add");
        let mut same = IndexedPackBuilder::new();
        same.insert("only", &[1]).expect("insert");
        assert_eq!(
            one.write(|_| Ok(vec![1]), nothing).expect("write"),
            same.finish().expect("finish").len() as u64
        );

        // An entry that reads differently the second time is refused.
        let mut writer = IndexedPackWriter::new();
        writer.add("growing").expect("add");
        let mut calls = 0u8;
        let result = writer.write(
            |_| {
                calls += 1;
                Ok::<_, &str>(vec![calls; usize::from(calls)])
            },
            |_| Ok(()),
        );
        assert!(matches!(result, Err(PackWriteError::Changed { name }) if name == "growing"));

        // A failing read or sink is passed through.
        let mut writer = IndexedPackWriter::new();
        writer.add("unreadable").expect("add");
        assert!(matches!(
            writer.write(|_| Err("disk on fire"), |_| Ok(())),
            Err(PackWriteError::Io("disk on fire"))
        ));
    }

    #[test]
    fn duplicates_and_bad_alignment_are_refused() {
        let mut builder = IndexedPackBuilder::new();
        builder.insert("same", b"1").expect("insert");
        builder.insert("same", b"2").expect("insert");
        assert_eq!(
            builder.finish().unwrap_err(),
            IndexedBuildError::DuplicateName {
                name: "same".to_string()
            }
        );
        assert_eq!(
            IndexedPackBuilder::new()
                .alignment(24)
                .finish()
                .unwrap_err(),
            IndexedBuildError::BadAlignment { alignment: 24 }
        );
    }

    #[test]
    fn the_run_length_codec_round_trips_awkward_inputs() {
        let mut mixed = Vec::new();
        for i in 0..2000u32 {
            mixed.push((i % 7) as u8);
            if i % 50 == 0 {
                mixed.extend_from_slice(&[9u8; 400]);
            }
        }
        for input in [
            &b""[..],
            b"a",
            b"aa",
            b"aaa",
            &mixed,
            &[5u8; 131],
            &[5u8; 1000],
        ] {
            let packed = RleCodec.compress(input).expect("compress");
            assert_eq!(
                RleCodec.decompress(&packed, input.len()).as_deref(),
                Some(input)
            );
            assert!(RleCodec.decompress(&packed, input.len() + 1).is_none());
        }
        assert!(RleCodec.decompress(&[200], 100).is_none(), "truncated run");
    }

    #[test]
    fn a_run_that_overshoots_the_declared_length_is_refused() {
        // Control byte 0x80 is a run of three; two bytes were declared.
        assert!(RleCodec.decompress(&[0x80, 7], 2).is_none());
        // A literal of three bytes does not fit two either.
        assert!(RleCodec.decompress(&[2, 1, 2, 3], 2).is_none());
        assert_eq!(RleCodec.decompress(&[0x80, 7], 3), Some(vec![7, 7, 7]));
    }

    /// A pack of two entries whose fields the tests below edit.
    fn pair() -> Vec<u8> {
        let mut builder = IndexedPackBuilder::new();
        builder.insert("alpha", b"first").expect("insert");
        builder.insert("beta", b"second").expect("insert");
        builder.finish().expect("finish")
    }

    #[test]
    fn a_header_that_is_not_ours_is_told_apart() {
        assert_eq!(
            IndexedPack::parse(&[0u8; 64]).unwrap_err(),
            IndexedPackError::NotAPack
        );
        assert!(IndexedPack::is_indexed(&pair()));
        assert!(!IndexedPack::is_indexed(&[0u8; 64]));
        assert!(!IndexedPack::is_indexed(b"RENEW"));
        let mut bad = pair();
        bad[8] = 9;
        reseal(&mut bad);
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::UnknownFormat { found: 9 }
        );
        let mut bad = pair();
        bad[12..16].copy_from_slice(&3u32.to_le_bytes());
        reseal(&mut bad);
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::BadAlignment { alignment: 3 }
        );
    }

    #[test]
    fn a_data_region_that_wraps_the_address_space_is_refused() {
        let mut bad = pair();
        bad[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        reseal(&mut bad);
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::TooLarge {
                field: "data_len",
                value: u64::MAX
            }
        );
        assert!(matches!(
            IndexedPack::prefix_len(&bad),
            Err(IndexedPackError::TooLarge { .. })
        ));
    }

    #[test]
    fn a_prefix_shorter_than_its_header_claims_is_refused() {
        let bytes = pair();
        let prefix = IndexedPack::prefix_len(&bytes).expect("prefix");
        assert_eq!(
            IndexedPack::parse_prefix(&bytes[..prefix - 1]).unwrap_err(),
            IndexedPackError::Truncated {
                needed: prefix as u64,
                len: prefix - 1
            }
        );
    }

    #[test]
    fn a_sealed_table_with_an_empty_or_unsorted_entry_is_refused() {
        let mut bad = pair();
        bad[HEADER_BYTES + 12..HEADER_BYTES + 16].copy_from_slice(&0u32.to_le_bytes());
        reseal(&mut bad);
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::EmptyName { index: 0 }
        );

        let mut bad = pair();
        let (first, second) = (HEADER_BYTES, HEADER_BYTES + ENTRY_BYTES);
        for at in 0..ENTRY_BYTES {
            bad.swap(first + at, second + at);
        }
        reseal(&mut bad);
        assert_eq!(
            IndexedPack::parse(&bad).unwrap_err(),
            IndexedPackError::Unsorted { index: 1 }
        );
    }

    #[test]
    fn an_empty_pack_answers_every_question_with_nothing() {
        let bytes = IndexedPackBuilder::new().finish().expect("finish");
        let pack = IndexedPack::parse(&bytes).expect("parse");
        assert!(pack.is_empty());
        assert_eq!(pack.entries(), []);
        assert_eq!(pack.names().count(), 0);
        assert_eq!(pack.total_len(), bytes.len() as u64);
        assert_eq!(pack.index_hash(), fnv1a64(&[]));
    }

    #[test]
    fn the_index_exposes_entries_names_and_a_build_identity() {
        let bytes = pair();
        let pack = IndexedPack::parse(&bytes).expect("parse");
        assert!(!pack.is_empty());
        assert_eq!(pack.entries().len(), 2);
        let mut names: Vec<&str> = pack.names().collect();
        names.sort_unstable();
        assert_eq!(names, ["alpha", "beta"]);
        let prefix = IndexedPack::prefix_len(&bytes).expect("prefix");
        assert_eq!(pack.index_hash(), fnv1a64(&bytes[HEADER_BYTES..prefix]));
        let mut other = IndexedPackBuilder::new();
        other.insert("alpha", b"first").expect("insert");
        other.insert("beta", b"changed").expect("insert");
        let other = IndexedPack::parse(&other.finish().expect("finish")).expect("parse");
        assert_ne!(pack.index_hash(), other.index_hash());
    }

    #[test]
    fn decoding_checks_the_stored_length_of_both_kinds_of_entry() {
        let mut builder = IndexedPackBuilder::new().codec(&RleCodec);
        builder.insert("plain", b"abc").expect("insert");
        builder.insert("zeros", &[0u8; 400]).expect("insert");
        let bytes = builder.finish().expect("finish");
        let pack = IndexedPack::parse(&bytes).expect("parse");

        let plain = pack.find("plain").expect("entry");
        assert_eq!(
            pack.decode_owned(plain, b"ab".to_vec(), None, true)
                .unwrap_err(),
            IndexedPackError::WrongStoredLength {
                expected: 3,
                actual: 2
            }
        );
        assert_eq!(
            pack.decode_owned(plain, b"abc".to_vec(), None, true)
                .expect("decode"),
            b"abc"
        );

        let zeros = pack.find("zeros").expect("entry");
        let stored = stored_of(&bytes, zeros).to_vec();
        assert_eq!(
            pack.decode_owned(zeros, stored.clone(), Some(&RleCodec), true)
                .expect("decode"),
            vec![0u8; 400]
        );
        assert_eq!(
            pack.decode(zeros, &stored[1..], Some(&RleCodec), true)
                .unwrap_err(),
            IndexedPackError::WrongStoredLength {
                expected: zeros.stored_len,
                actual: stored.len() - 1
            }
        );
        // Right length, wrong content: the codec refuses it by name.
        let garbled = vec![0xffu8; stored.len()];
        assert_eq!(
            pack.decode(zeros, &garbled, Some(&RleCodec), true)
                .unwrap_err(),
            IndexedPackError::Decompress {
                name: "zeros".to_string(),
                codec: RleCodec::ID
            }
        );
    }

    #[test]
    fn the_builder_refuses_what_the_format_cannot_hold() {
        struct Zero;
        impl PackCodec for Zero {
            fn id(&self) -> u32 {
                CODEC_STORED
            }
            fn compress(&self, _: &[u8]) -> Option<Vec<u8>> {
                None
            }
            fn decompress(&self, _: &[u8], _: usize) -> Option<Vec<u8>> {
                None
            }
        }
        let zero = Zero;
        assert_eq!(
            IndexedPackBuilder::new().codec(&zero).finish().unwrap_err(),
            IndexedBuildError::ReservedCodecId
        );
        assert!(zero.compress(b"x").is_none());
        assert!(zero.decompress(b"x", 1).is_none());

        let mut builder = IndexedPackBuilder::new();
        let mut writer = IndexedPackWriter::new();
        assert_eq!(builder.insert("", b"x"), Err(IndexedBuildError::EmptyName));
        assert_eq!(writer.add(""), Err(IndexedBuildError::EmptyName));
        let long = "n".repeat(MAX_NAME_BYTES + 1);
        let too_long = Err(IndexedBuildError::NameTooLong {
            len: MAX_NAME_BYTES + 1,
        });
        assert_eq!(builder.insert(&long, b"x"), too_long);
        assert_eq!(writer.add_stored(&long), too_long);
        assert!(builder.is_empty() && writer.is_empty());
    }

    #[test]
    fn builders_and_writers_report_what_they_hold() {
        let mut builder = IndexedPackBuilder::new().alignment(64).codec(&RleCodec);
        builder.insert_owned("a", vec![1]).expect("insert");
        builder.insert_stored_owned("b", vec![2]).expect("insert");
        assert_eq!(builder.len(), 2);
        assert!(!builder.is_empty());
        assert_eq!(
            format!("{builder:?}"),
            format!(
                "IndexedPackBuilder {{ entries: 2, alignment: Some(64), codec: Some({}) }}",
                RleCodec::ID
            )
        );
        let bytes = builder.finish().expect("finish");
        let pack = IndexedPack::parse(&bytes).expect("parse");
        assert_eq!(pack.find("b").expect("entry").codec, CODEC_STORED);

        let mut writer = IndexedPackWriter::new();
        writer.add("a").expect("add");
        assert_eq!(writer.len(), 1);
        assert!(!writer.is_empty());
        assert_eq!(
            format!("{writer:?}"),
            "IndexedPackWriter { entries: 1, alignment: None, codec: None }"
        );
    }

    #[test]
    fn every_build_error_says_what_was_wrong() {
        let builds = [
            (
                IndexedBuildError::DuplicateName { name: "n".into() },
                "two entries are named `n`",
            ),
            (IndexedBuildError::EmptyName, "an entry has an empty name"),
            (
                IndexedBuildError::NameTooLong { len: 70000 },
                "a 70000-byte name",
            ),
            (
                IndexedBuildError::BadAlignment { alignment: 5 },
                "alignment 5",
            ),
            (
                IndexedBuildError::TooLarge {
                    field: "f",
                    value: 3,
                },
                "`f` would be 3",
            ),
            (IndexedBuildError::ReservedCodecId, "codec id 0 is reserved"),
        ];
        for (error, text) in builds {
            let shown = error.to_string();
            assert!(shown.contains(text), "{shown:?} should contain {text:?}");
        }

        let build: PackWriteError<String> = IndexedBuildError::EmptyName.into();
        assert_eq!(build.to_string(), "an entry has an empty name");
        assert_eq!(PackWriteError::Io("disk".to_string()).to_string(), "disk");
        assert_eq!(
            PackWriteError::<String>::Changed { name: "w".into() }.to_string(),
            "entry `w` changed while the pack was being written"
        );
    }

    #[test]
    fn every_error_says_what_was_wrong() {
        let cases: Vec<(IndexedPackError, &str)> = vec![
            (IndexedPackError::NotAPack, "magic does not match"),
            (IndexedPackError::UnknownFormat { found: 7 }, "format 7"),
            (
                IndexedPackError::Truncated { needed: 64, len: 3 },
                "needs 64 bytes here but only 3",
            ),
            (IndexedPackError::HeaderHash, "header is damaged"),
            (IndexedPackError::IndexHash, "index is damaged"),
            (
                IndexedPackError::BadAlignment { alignment: 3 },
                "alignment 3",
            ),
            (
                IndexedPackError::TooLarge {
                    field: "x",
                    value: 9,
                },
                "`x` is 9",
            ),
            (IndexedPackError::NamesNotUtf8, "not UTF-8"),
            (
                IndexedPackError::NameOutOfRange { index: 4 },
                "entry 4 has a name outside",
            ),
            (
                IndexedPackError::EmptyName { index: 5 },
                "entry 5 has an empty name",
            ),
            (
                IndexedPackError::NameTooLong {
                    index: 6,
                    len: 99999,
                },
                "entry 6 has a 99999-byte name",
            ),
            (
                IndexedPackError::PathHash { index: 7 },
                "entry 7 records a path hash",
            ),
            (
                IndexedPackError::Unsorted { index: 8 },
                "entry 8 is out of order",
            ),
            (
                IndexedPackError::DataOutOfRange {
                    index: 9,
                    offset: 10,
                    len: 11,
                },
                "entry 9 claims bytes 10..+11",
            ),
            (
                IndexedPackError::Misaligned {
                    index: 1,
                    offset: 13,
                },
                "entry 1 starts at 13",
            ),
            (
                IndexedPackError::StoredLength { index: 2 },
                "entry 2 is uncompressed",
            ),
            (
                IndexedPackError::SizeMismatch {
                    declared: 100,
                    actual: 90,
                },
                "100 bytes but 90 were supplied",
            ),
            (
                IndexedPackError::WrongStoredLength {
                    expected: 5,
                    actual: 4,
                },
                "stores 5 bytes but 4",
            ),
            (
                IndexedPackError::MissingCodec {
                    name: "m".into(),
                    codec: RleCodec::ID,
                },
                "entry `m` is compressed with codec `RLE1`",
            ),
            (
                IndexedPackError::Decompress {
                    name: "d".into(),
                    codec: 1,
                },
                "codec 0x00000001 could not decompress entry `d`",
            ),
            (
                IndexedPackError::ContentHash { name: "c".into() },
                "entry `c` is damaged",
            ),
        ];
        for (error, text) in cases {
            let shown = error.to_string();
            assert!(shown.contains(text), "{shown:?} should contain {text:?}");
        }
    }
}
