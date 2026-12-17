//! The save container: named, versioned, checksummed sections.
//!
//! ```text
//! offset  size  field
//!      0     8  magic "RNWSAVE" 0x1A
//!      8     2  container revision (1)
//!     10     2  header length (48)
//!     12     4  application tag
//!     16     4  application version
//!     20     4  section count
//!     24     4  section table length, bytes
//!     28     4  CRC-32 of the section table
//!     32     8  file length, bytes
//!     40     4  reserved (0)
//!     44     4  CRC-32 of bytes 0..44
//!     48     …  section table: per section
//!                 name (length-prefixed), version u32, codec u8,
//!                 stride u32, offset u64, stored length u64,
//!                 raw length u64, CRC-32 of the raw bytes
//!      …     …  section payloads, in table order, end to end
//!    end-8   8  XXH64 of everything before it
//! ```
//!
//! All integers are little-endian. A file is accepted only if its
//! length, both header checksums, the layout of its table, the whole
//! file hash, and each decoded section's checksum all agree. Anything
//! else is refused by name; nothing is ever partially loaded.

use crate::binary::{Reader, Writer};
use crate::error::SaveError;
use crate::hash::{crc32, hash64};
use crate::lz4;

const MAGIC: [u8; 8] = *b"RNWSAVE\x1A";
const CONTAINER_VERSION: u16 = 1;
const HEADER_LEN: usize = 48;
/// The header length as the header itself records it.
const HEADER_LEN_FIELD: u16 = 48;
const TRAILER_LEN: usize = 8;
/// The fewest bytes one table entry can occupy (a one-character name).
const MIN_ENTRY_LEN: usize = 2 + 4 + 1 + 4 + 8 + 8 + 8 + 4;
/// The longest section name, in bytes.
pub const MAX_SECTION_NAME: usize = 64;

/// How a section's bytes are stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    /// As they are.
    None,
    /// As one LZ4 block. A section that does not shrink is stored as it
    /// is instead, so asking for compression never makes a file larger.
    #[default]
    Lz4,
    /// As one LZ4 block found by the slower, more thorough search:
    /// smaller on disk, slower to write, read by the same decompressor.
    /// For saves written rarely, or data shipped with a game.
    Lz4High,
}

const CODEC_NONE: u8 = 0;
const CODEC_LZ4: u8 = 1;

/// What a reader will accept, whatever a file declares.
///
/// A save is external data: a damaged or hostile one may declare any
/// size. These bounds are checked before anything is allocated. The
/// writer holds itself to the same bounds
/// ([`SaveBuilder::finish_within`]), so a file is refused when it is
/// written rather than when it is next read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most sections a file may have.
    pub max_sections: usize,
    /// The most bytes one section may decode to.
    pub max_section_bytes: usize,
    /// The most bytes all sections together may decode to.
    pub max_total_bytes: usize,
}

impl Default for Limits {
    /// 4096 sections, 256 MiB per section, 256 MiB in total: room for
    /// a large save, while a tampered file of about a megabyte (LZ4
    /// expands at most 255 times) cannot make a reader decode gigabytes.
    /// A game with larger saves raises them.
    fn default() -> Self {
        Self {
            max_sections: 4096,
            max_section_bytes: 256 << 20,
            max_total_bytes: 256 << 20,
        }
    }
}

impl Limits {
    /// The largest file, in bytes, that can hold a save within these
    /// limits: every section stored uncompressed (a section is never
    /// stored larger than its raw bytes), plus the header, the longest
    /// possible table and the trailer. Saturates instead of overflowing.
    #[must_use]
    pub const fn max_file_bytes(&self) -> usize {
        let table = self
            .max_sections
            .saturating_mul(MIN_ENTRY_LEN - 1 + MAX_SECTION_NAME);
        self.max_total_bytes
            .saturating_add(table)
            .saturating_add(HEADER_LEN + TRAILER_LEN)
    }
}

/// Whether `name` can name a section: 1 to 64 printable ASCII
/// characters.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SECTION_NAME
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

fn check_name(name: &str) -> Result<(), SaveError> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(SaveError::InvalidSectionName {
            name: name.to_owned(),
        })
    }
}

/// Rearrange `rows` records of `stride` bytes so that byte 0 of every
/// record comes first, then byte 1 of every record, and so on.
///
/// Fields of neighbouring records usually resemble each other far more
/// than neighbouring fields of one record do; laying a table out by
/// column puts the similar bytes side by side, where the compressor can
/// find them.
fn to_columns(records: &[u8], stride: usize, out: &mut Vec<u8>) {
    out.reserve(records.len());
    for column in 0..stride {
        out.extend(records.iter().skip(column).step_by(stride));
    }
}

/// The inverse of [`to_columns`].
fn from_columns(columns: &[u8], stride: usize) -> Vec<u8> {
    let rows = columns.len() / stride.max(1);
    let mut records = vec![0_u8; columns.len()];
    for (column, bytes) in columns.chunks_exact(rows.max(1)).enumerate() {
        for (slot, &byte) in records.iter_mut().skip(column).step_by(stride).zip(bytes) {
            *slot = byte;
        }
    }
    records
}

/// A section encoded and waiting to be laid out.
#[derive(Debug)]
struct Pending {
    name: String,
    version: u32,
    codec: u8,
    stride: u32,
    raw_len: u64,
    crc: u32,
    stored: Vec<u8>,
}

/// Assembles a save file from sections.
#[derive(Debug)]
pub struct SaveBuilder {
    app_tag: [u8; 4],
    app_version: u32,
    sections: Vec<Pending>,
    compressor: lz4::Compressor,
    scratch: Vec<u8>,
}

impl SaveBuilder {
    /// Start a save for the application identified by `app_tag` (four
    /// bytes of its choosing, so one application's saves are refused by
    /// another) at format version `app_version`.
    #[must_use]
    pub fn new(app_tag: [u8; 4], app_version: u32) -> Self {
        Self {
            app_tag,
            app_version,
            sections: Vec::new(),
            compressor: lz4::Compressor::new(),
            scratch: Vec::new(),
        }
    }

    /// Add a section of opaque bytes.
    ///
    /// `name` identifies the section for ever (1 to 64 printable ASCII
    /// characters); `version` is the version of *this section's* layout,
    /// which migrations key on.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSectionName`] and
    /// [`SaveError::DuplicateSection`].
    pub fn section(
        &mut self,
        name: &str,
        version: u32,
        bytes: &[u8],
        compression: Compression,
    ) -> Result<&mut Self, SaveError> {
        self.add(name, version, bytes, 1, compression)
    }

    /// Add a section holding a table of fixed-size records, `stride`
    /// bytes each.
    ///
    /// When compressed, the table is stored column by column, which
    /// lets the compressor find the repetition between records that
    /// their interleaved fields hide. The reader gets the records back
    /// exactly as given.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidStride`] if `stride` is zero or `bytes` is
    /// not a whole number of records, and the errors of
    /// [`section`](Self::section).
    pub fn records(
        &mut self,
        name: &str,
        version: u32,
        bytes: &[u8],
        stride: u32,
        compression: Compression,
    ) -> Result<&mut Self, SaveError> {
        let whole = usize::try_from(stride)
            .ok()
            .filter(|&stride| stride != 0)
            .is_some_and(|stride| bytes.len().is_multiple_of(stride));
        if !whole {
            return Err(SaveError::InvalidStride {
                name: name.to_owned(),
                stride,
                len: bytes.len() as u64,
            });
        }
        self.add(name, version, bytes, stride, compression)
    }

    fn add(
        &mut self,
        name: &str,
        version: u32,
        bytes: &[u8],
        stride: u32,
        compression: Compression,
    ) -> Result<&mut Self, SaveError> {
        check_name(name)?;
        if self.sections.iter().any(|section| section.name == name) {
            return Err(SaveError::DuplicateSection {
                name: name.to_owned(),
            });
        }
        let mut codec = CODEC_NONE;
        let mut stored = Vec::new();
        if compression != Compression::None && !bytes.is_empty() {
            let source = if stride > 1 {
                self.scratch.clear();
                to_columns(
                    bytes,
                    usize::try_from(stride).unwrap_or(1),
                    &mut self.scratch,
                );
                self.scratch.as_slice()
            } else {
                bytes
            };
            if compression == Compression::Lz4High {
                self.compressor.compress_high(source, &mut stored);
            } else {
                self.compressor.compress(source, &mut stored);
            }
            if stored.len() < bytes.len() {
                codec = CODEC_LZ4;
            }
        }
        if codec == CODEC_NONE {
            stored.clear();
            stored.extend_from_slice(bytes);
        }
        self.sections.push(Pending {
            name: name.to_owned(),
            version,
            codec,
            stride,
            raw_len: bytes.len() as u64,
            crc: crc32(bytes),
            stored,
        });
        Ok(self)
    }

    /// The application format version this save is being written at.
    #[must_use]
    pub const fn app_version(&self) -> u32 {
        self.app_version
    }

    /// The application tag this save is being written for.
    #[must_use]
    pub const fn app_tag(&self) -> [u8; 4] {
        self.app_tag
    }

    /// Check the save against the bounds a reader with `limits` will
    /// apply: the section count, each section's size and the total.
    ///
    /// # Errors
    ///
    /// [`SaveError::LimitExceeded`] naming the first bound the save
    /// breaks — exactly the error reading it back would give.
    pub fn check(&self, limits: &Limits) -> Result<(), SaveError> {
        if self.sections.len() > limits.max_sections {
            return Err(exceeded(
                "the section count",
                limits.max_sections,
                self.sections.len() as u64,
            ));
        }
        let mut total = 0_u64;
        for section in &self.sections {
            if section.raw_len > limits.max_section_bytes as u64 {
                return Err(exceeded(
                    "a section's size",
                    limits.max_section_bytes,
                    section.raw_len,
                ));
            }
            total = total.saturating_add(section.raw_len);
            if total > limits.max_total_bytes as u64 {
                return Err(exceeded("the total size", limits.max_total_bytes, total));
            }
        }
        Ok(())
    }

    /// The finished file, refused if a reader with `limits` would refuse
    /// it (see [`check`](Self::check)). Use this — not
    /// [`finish`](Self::finish) — whenever the file will be read back
    /// under known limits, so an unloadable save is an error now and
    /// not a lost save later.
    ///
    /// # Errors
    ///
    /// As [`check`](Self::check).
    pub fn finish_within(self, limits: &Limits) -> Result<Vec<u8>, SaveError> {
        self.check(limits)?;
        Ok(self.finish())
    }

    /// How many sections have been added.
    #[must_use]
    pub const fn section_count(&self) -> usize {
        self.sections.len()
    }

    /// Whether a section called `name` has been added.
    #[must_use]
    pub fn has_section(&self, name: &str) -> bool {
        self.sections.iter().any(|section| section.name == name)
    }

    /// Add a section exactly as `view` stores it — compressed or not —
    /// without decoding or re-encoding it (for copying a save).
    ///
    /// # Errors
    ///
    /// [`SaveError::DuplicateSection`], and the errors of
    /// [`SaveView::stored`].
    pub(crate) fn push_stored(
        &mut self,
        view: &SaveView<'_>,
        entry: &Entry,
    ) -> Result<&mut Self, SaveError> {
        if self
            .sections
            .iter()
            .any(|section| section.name == entry.name)
        {
            return Err(SaveError::DuplicateSection {
                name: entry.name.clone(),
            });
        }
        self.sections.push(Pending {
            name: entry.name.clone(),
            version: entry.version,
            codec: entry.codec,
            stride: entry.stride,
            raw_len: entry.raw_len,
            crc: entry.crc,
            stored: view.stored(entry)?.to_vec(),
        });
        Ok(self)
    }

    /// The finished file, with no limit checked: a reader may refuse a
    /// file over its [`Limits`]. Prefer
    /// [`finish_within`](Self::finish_within).
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        // The table's length does not depend on the offsets in it, so
        // it is measured first and the offsets follow from that.
        let table_len: usize = self
            .sections
            .iter()
            .map(|section| MIN_ENTRY_LEN - 1 + section.name.len())
            .sum();
        let mut offset = (HEADER_LEN + table_len) as u64;
        let mut table = Writer::with_capacity(table_len);
        for section in &self.sections {
            table.str(&section.name);
            table.u32(section.version);
            table.u8(section.codec);
            table.u32(section.stride);
            table.u64(offset);
            table.u64(section.stored.len() as u64);
            table.u64(section.raw_len);
            table.u32(section.crc);
            offset += section.stored.len() as u64;
        }
        let table = table.into_bytes();
        let file_len = offset + TRAILER_LEN as u64;

        let mut file = Writer::with_capacity(usize::try_from(file_len).unwrap_or(0));
        file.raw(&MAGIC);
        file.u16(CONTAINER_VERSION);
        file.u16(HEADER_LEN_FIELD);
        file.raw(&self.app_tag);
        file.u32(self.app_version);
        file.u32(u32::try_from(self.sections.len()).unwrap_or(u32::MAX));
        file.u32(u32::try_from(table.len()).unwrap_or(u32::MAX));
        file.u32(crc32(&table));
        file.u64(file_len);
        file.u32(0);
        let header_crc = crc32(file.as_bytes());
        file.u32(header_crc);
        file.raw(&table);
        for section in &self.sections {
            file.raw(&section.stored);
        }
        let hash = hash64(file.as_bytes(), 0);
        file.u64(hash);
        file.into_bytes()
    }
}

/// One row of a file's section table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The section's name.
    pub name: String,
    /// The version of the section's layout.
    pub version: u32,
    /// Bytes per record for a record table; 1 for opaque bytes.
    pub stride: u32,
    /// Bytes the section occupies in the file.
    pub stored_len: u64,
    /// Bytes the section decodes to.
    pub raw_len: u64,
    codec: u8,
    offset: u64,
    crc: u32,
}

impl Entry {
    /// Whether the section is stored compressed.
    #[must_use]
    pub const fn is_compressed(&self) -> bool {
        self.codec != CODEC_NONE
    }
}

/// A save file whose framing has been verified, with sections decoded
/// only when asked for.
///
/// Opening checks the length, the header, the table and the whole-file
/// hash. Use it to look at a file — list its sections, read a small
/// metadata section — without paying to decompress everything;
/// [`SaveFile::parse`] is this plus decoding every section.
#[derive(Debug)]
pub struct SaveView<'a> {
    bytes: &'a [u8],
    app_tag: [u8; 4],
    app_version: u32,
    entries: Vec<Entry>,
}

fn malformed(reason: &'static str) -> SaveError {
    SaveError::MalformedTable { reason }
}

fn exceeded(what: &'static str, limit: usize, found: u64) -> SaveError {
    SaveError::LimitExceeded {
        what,
        limit: limit as u64,
        found,
    }
}

/// The fixed-size header, verified on its own.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Header {
    pub(crate) app_tag: [u8; 4],
    pub(crate) app_version: u32,
    section_count: u32,
    table_len: u32,
    table_crc: u32,
    pub(crate) file_len: u64,
}

/// The header's length, for readers that fetch it on its own.
pub(crate) const HEADER_BYTES: usize = HEADER_LEN;
/// The trailer's length (the whole-file hash at the end).
pub(crate) const TRAILER_BYTES: usize = TRAILER_LEN;

impl Header {
    /// Parse and verify the first bytes of a file (at least
    /// [`HEADER_BYTES`] of them; more are ignored).
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, SaveError> {
        let header = bytes
            .get(..HEADER_LEN)
            .ok_or(if bytes.starts_with(&MAGIC) {
                SaveError::Truncated {
                    expected: HEADER_LEN as u64,
                    found: bytes.len() as u64,
                }
            } else {
                SaveError::BadMagic
            })?;
        let mut reader = Reader::new(header);
        if reader.raw(MAGIC.len())? != MAGIC {
            return Err(SaveError::BadMagic);
        }
        let container_version = reader.u16()?;
        let header_len = reader.u16()?;
        let mut app_tag = [0_u8; 4];
        app_tag.copy_from_slice(reader.raw(4)?);
        let app_version = reader.u32()?;
        let section_count = reader.u32()?;
        let table_len = reader.u32()?;
        let table_crc = reader.u32()?;
        let file_len = reader.u64()?;
        let _reserved = reader.u32()?;
        let header_crc = reader.u32()?;
        if crc32(header.get(..HEADER_LEN - 4).unwrap_or(&[])) != header_crc {
            return Err(SaveError::HeaderChecksum);
        }
        if container_version != CONTAINER_VERSION || header_len != HEADER_LEN_FIELD {
            return Err(SaveError::UnsupportedContainer {
                version: container_version,
            });
        }
        Ok(Self {
            app_tag,
            app_version,
            section_count,
            table_len,
            table_crc,
            file_len,
        })
    }

    /// Hold the header to a file actually `actual_len` bytes long.
    pub(crate) fn check_len(&self, actual_len: u64) -> Result<(), SaveError> {
        if self.file_len > actual_len {
            return Err(SaveError::Truncated {
                expected: self.file_len,
                found: actual_len,
            });
        }
        if self.file_len < actual_len {
            return Err(SaveError::TrailingBytes {
                count: usize::try_from(actual_len - self.file_len).unwrap_or(usize::MAX),
            });
        }
        if self.file_len < (HEADER_LEN + TRAILER_LEN) as u64 {
            return Err(malformed("the file is too short to hold its trailer"));
        }
        Ok(())
    }

    /// Where the table ends (it starts right after the header), checked
    /// against the file length and `limits`. Call after
    /// [`check_len`](Self::check_len).
    pub(crate) fn table_end(&self, limits: &Limits) -> Result<usize, SaveError> {
        let section_count = usize::try_from(self.section_count).unwrap_or(usize::MAX);
        if section_count > limits.max_sections {
            return Err(exceeded(
                "the section count",
                limits.max_sections,
                u64::from(self.section_count),
            ));
        }
        let body_end = self.file_len - TRAILER_LEN as u64;
        let table_end = HEADER_LEN
            .checked_add(usize::try_from(self.table_len).unwrap_or(usize::MAX))
            .filter(|&end| end as u64 <= body_end)
            .ok_or(malformed("the table runs past the end of the file"))?;
        if section_count.saturating_mul(MIN_ENTRY_LEN) > table_end - HEADER_LEN {
            return Err(malformed("the table is too short for its section count"));
        }
        Ok(table_end)
    }

    /// Verify and read the section table (the bytes from the end of the
    /// header to [`table_end`](Self::table_end)).
    pub(crate) fn entries(&self, table: &[u8], limits: &Limits) -> Result<Vec<Entry>, SaveError> {
        if crc32(table) != self.table_crc {
            return Err(SaveError::TableChecksum);
        }
        // A length beyond this machine's memory saturates: no section can
        // then be read from it, and every stored length is checked
        // against the bytes actually held before it is used.
        let body_end = usize::try_from(self.file_len - TRAILER_LEN as u64).unwrap_or(usize::MAX);
        SaveView::read_table(
            table,
            usize::try_from(self.section_count).unwrap_or(usize::MAX),
            HEADER_LEN + table.len(),
            body_end,
            limits,
        )
    }
}

impl<'a> SaveView<'a> {
    /// Verify the framing of `bytes`.
    ///
    /// # Errors
    ///
    /// A [`SaveError`] naming the first thing that is wrong: the magic,
    /// the length, a checksum, the table's layout, or a declared size
    /// over `limits`.
    pub fn open(bytes: &'a [u8], limits: &Limits) -> Result<Self, SaveError> {
        let header = Header::parse(bytes)?;
        header.check_len(bytes.len() as u64)?;
        let body_end = bytes.len() - TRAILER_LEN;
        let (body, trailer) = bytes.split_at(body_end);
        let stored_hash = Reader::new(trailer).u64()?;
        if hash64(body, 0) != stored_hash {
            return Err(SaveError::FileChecksum);
        }
        let table_end = header.table_end(limits)?;
        let table = bytes.get(HEADER_LEN..table_end).unwrap_or(&[]);
        let entries = header.entries(table, limits)?;
        Ok(Self {
            bytes,
            app_tag: header.app_tag,
            app_version: header.app_version,
            entries,
        })
    }

    fn read_table(
        table: &[u8],
        section_count: usize,
        payload_start: usize,
        payload_end: usize,
        limits: &Limits,
    ) -> Result<Vec<Entry>, SaveError> {
        let mut reader = Reader::new(table);
        let mut entries: Vec<Entry> = Vec::with_capacity(section_count);
        let mut next_offset = payload_start as u64;
        let mut total_raw = 0_u64;
        for _ in 0..section_count {
            let name = reader.str()?;
            check_name(name)?;
            if entries.iter().any(|entry| entry.name == name) {
                return Err(SaveError::DuplicateSection {
                    name: name.to_owned(),
                });
            }
            let entry = Entry {
                name: name.to_owned(),
                version: reader.u32()?,
                codec: reader.u8()?,
                stride: reader.u32()?,
                offset: reader.u64()?,
                stored_len: reader.u64()?,
                raw_len: reader.u64()?,
                crc: reader.u32()?,
            };
            // Payloads sit end to end in table order, so every offset is
            // implied by the ones before it. Holding the file to that
            // leaves no room for overlapping or stray bytes.
            if entry.offset != next_offset {
                return Err(malformed(
                    "a section does not start where the previous one ends",
                ));
            }
            next_offset = entry
                .offset
                .checked_add(entry.stored_len)
                .filter(|&end| end <= payload_end as u64)
                .ok_or(malformed("a section runs past the end of the file"))?;
            if entry.raw_len > limits.max_section_bytes as u64 {
                return Err(exceeded(
                    "a section's size",
                    limits.max_section_bytes,
                    entry.raw_len,
                ));
            }
            total_raw = total_raw.saturating_add(entry.raw_len);
            if total_raw > limits.max_total_bytes as u64 {
                return Err(exceeded(
                    "the total size",
                    limits.max_total_bytes,
                    total_raw,
                ));
            }
            let plausible = match entry.codec {
                CODEC_NONE => entry.raw_len == entry.stored_len,
                // No LZ4 block expands by more than 255 times, so a
                // larger claim is false whatever the bytes are.
                CODEC_LZ4 => entry.raw_len <= entry.stored_len.saturating_mul(255),
                _ => return Err(malformed("a section uses an unknown codec")),
            };
            if !plausible {
                return Err(malformed("a section's lengths contradict each other"));
            }
            if entry.stride == 0 || !entry.raw_len.is_multiple_of(u64::from(entry.stride)) {
                return Err(SaveError::InvalidStride {
                    name: entry.name,
                    stride: entry.stride,
                    len: entry.raw_len,
                });
            }
            entries.push(entry);
        }
        reader.finish()?;
        if next_offset != payload_end as u64 {
            return Err(malformed("bytes are left over after the last section"));
        }
        Ok(entries)
    }

    /// The application tag the file carries.
    #[must_use]
    pub const fn app_tag(&self) -> [u8; 4] {
        self.app_tag
    }

    /// The application format version the file was written at.
    #[must_use]
    pub const fn app_version(&self) -> u32 {
        self.app_version
    }

    /// Refuse a file written by a different application.
    ///
    /// # Errors
    ///
    /// [`SaveError::WrongApp`].
    pub fn expect_app(&self, wanted: [u8; 4]) -> Result<(), SaveError> {
        if self.app_tag == wanted {
            Ok(())
        } else {
            Err(SaveError::WrongApp {
                found: self.app_tag,
                wanted,
            })
        }
    }

    /// The section table, in file order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The table row of the section called `name`.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Decode and verify one section.
    ///
    /// # Errors
    ///
    /// [`SaveError::MissingSection`], [`SaveError::Lz4`] for compressed
    /// bytes that do not decode, and [`SaveError::SectionChecksum`].
    pub fn decode(&self, name: &str) -> Result<Vec<u8>, SaveError> {
        let entry = self.entry(name).ok_or_else(|| SaveError::MissingSection {
            name: name.to_owned(),
        })?;
        self.decode_entry(entry)
    }

    /// The bytes `entry` occupies in the file, as stored.
    pub(crate) fn stored(&self, entry: &Entry) -> Result<&'a [u8], SaveError> {
        // `open` checked every offset and length against the file, and
        // every length against the limits, so these conversions hold.
        let start = usize::try_from(entry.offset).unwrap_or(usize::MAX);
        let stored_len = usize::try_from(entry.stored_len).unwrap_or(usize::MAX);
        start
            .checked_add(stored_len)
            .and_then(|end| self.bytes.get(start..end))
            .ok_or(malformed("a section runs past the end of the file"))
    }

    fn decode_entry(&self, entry: &Entry) -> Result<Vec<u8>, SaveError> {
        entry.decode_stored(self.stored(entry)?)
    }

    /// The file's own hash: the XXH64 of everything before the trailer,
    /// which [`open`](Self::open) verified. Two files with the same hash
    /// are, for every practical purpose, the same file, so it serves as
    /// the file's fingerprint.
    #[must_use]
    pub fn file_hash(&self) -> u64 {
        let trailer = self
            .bytes
            .len()
            .checked_sub(TRAILER_LEN)
            .and_then(|start| self.bytes.get(start..))
            .unwrap_or(&[]);
        Reader::new(trailer).u64().unwrap_or(0)
    }
}

impl Entry {
    /// Where the section's stored bytes start in the file.
    pub(crate) const fn offset(&self) -> u64 {
        self.offset
    }

    /// Decode and verify the section from its stored bytes (exactly
    /// `stored_len` of them, read from [`offset`](Self::offset)).
    pub(crate) fn decode_stored(&self, stored: &[u8]) -> Result<Vec<u8>, SaveError> {
        let entry = self;
        if stored.len() as u64 != entry.stored_len {
            return Err(malformed("a section runs past the end of the file"));
        }
        let raw_len = usize::try_from(entry.raw_len).unwrap_or(usize::MAX);
        let raw = if entry.codec == CODEC_LZ4 {
            let mut unpacked = Vec::new();
            lz4::decompress(stored, raw_len, &mut unpacked).map_err(|error| SaveError::Lz4 {
                name: entry.name.clone(),
                error,
            })?;
            if entry.stride > 1 {
                from_columns(&unpacked, usize::try_from(entry.stride).unwrap_or(1))
            } else {
                unpacked
            }
        } else {
            stored.to_vec()
        };
        if crc32(&raw) != entry.crc {
            return Err(SaveError::SectionChecksum {
                name: entry.name.clone(),
            });
        }
        Ok(raw)
    }
}

/// One decoded section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    /// The section's name.
    pub name: String,
    /// The version of the section's layout.
    pub version: u32,
    /// Bytes per record for a record table; 1 for opaque bytes.
    pub stride: u32,
    /// The section's bytes, exactly as they were given to the builder.
    pub data: Vec<u8>,
}

/// A save file, fully verified and decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFile {
    app_tag: [u8; 4],
    app_version: u32,
    sections: Vec<Section>,
}

impl SaveFile {
    /// An empty save, for building one section at a time or as the
    /// starting point of a migration.
    #[must_use]
    pub const fn new(app_tag: [u8; 4], app_version: u32) -> Self {
        Self {
            app_tag,
            app_version,
            sections: Vec::new(),
        }
    }

    /// Verify and decode every section of `bytes`.
    ///
    /// # Errors
    ///
    /// The first [`SaveError`] the file earns. Nothing is returned for a
    /// file that is wrong anywhere.
    pub fn parse(bytes: &[u8], limits: &Limits) -> Result<Self, SaveError> {
        Self::from_view(&SaveView::open(bytes, limits)?)
    }

    /// Decode and verify every section of a file already opened.
    pub(crate) fn from_view(view: &SaveView<'_>) -> Result<Self, SaveError> {
        let mut sections = Vec::with_capacity(view.entries.len());
        for entry in &view.entries {
            sections.push(Section {
                name: entry.name.clone(),
                version: entry.version,
                stride: entry.stride,
                data: view.decode_entry(entry)?,
            });
        }
        Ok(Self {
            app_tag: view.app_tag,
            app_version: view.app_version,
            sections,
        })
    }

    /// The application tag the file carries.
    #[must_use]
    pub const fn app_tag(&self) -> [u8; 4] {
        self.app_tag
    }

    /// The application format version the file is at.
    #[must_use]
    pub const fn app_version(&self) -> u32 {
        self.app_version
    }

    /// Declare the file to be at `version` (migrations do this once
    /// their steps have run).
    pub const fn set_app_version(&mut self, version: u32) {
        self.app_version = version;
    }

    /// Refuse a file written by a different application.
    ///
    /// # Errors
    ///
    /// [`SaveError::WrongApp`].
    pub fn expect_app(&self, wanted: [u8; 4]) -> Result<(), SaveError> {
        if self.app_tag == wanted {
            Ok(())
        } else {
            Err(SaveError::WrongApp {
                found: self.app_tag,
                wanted,
            })
        }
    }

    /// Every section, in file order.
    #[must_use]
    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// The section called `name`.
    #[must_use]
    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|section| section.name == name)
    }

    /// The section called `name`, mutably.
    #[must_use]
    pub fn section_mut(&mut self, name: &str) -> Option<&mut Section> {
        self.sections
            .iter_mut()
            .find(|section| section.name == name)
    }

    /// The section called `name`.
    ///
    /// # Errors
    ///
    /// [`SaveError::MissingSection`].
    pub fn require(&self, name: &str) -> Result<&Section, SaveError> {
        self.section(name).ok_or_else(|| SaveError::MissingSection {
            name: name.to_owned(),
        })
    }

    /// A binary reader over the section called `name`.
    ///
    /// # Errors
    ///
    /// [`SaveError::MissingSection`].
    pub fn reader(&self, name: &str) -> Result<Reader<'_>, SaveError> {
        self.require(name).map(|section| Reader::new(&section.data))
    }

    /// Add a section, or replace the one of the same name.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSectionName`].
    pub fn insert(&mut self, name: &str, version: u32, data: Vec<u8>) -> Result<(), SaveError> {
        check_name(name)?;
        match self.section_mut(name) {
            Some(section) => {
                section.version = version;
                section.stride = 1;
                section.data = data;
            }
            None => self.sections.push(Section {
                name: name.to_owned(),
                version,
                stride: 1,
                data,
            }),
        }
        Ok(())
    }

    /// Remove and return the section called `name`.
    pub fn remove(&mut self, name: &str) -> Option<Section> {
        let index = self
            .sections
            .iter()
            .position(|section| section.name == name)?;
        Some(self.sections.remove(index))
    }

    /// Give the section called `from` the name `to`. Answers whether
    /// there was such a section.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSectionName`] and
    /// [`SaveError::DuplicateSection`] if `to` is already taken.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<bool, SaveError> {
        check_name(to)?;
        if from != to && self.section(to).is_some() {
            return Err(SaveError::DuplicateSection {
                name: to.to_owned(),
            });
        }
        Ok(self
            .section_mut(from)
            .map(|section| to.clone_into(&mut section.name))
            .is_some())
    }

    /// Encode the file again, every section with `compression`.
    ///
    /// # Errors
    ///
    /// None for a file this type produced; the builder's errors
    /// otherwise.
    pub fn encode(&self, compression: Compression) -> Result<Vec<u8>, SaveError> {
        let mut builder = SaveBuilder::new(self.app_tag, self.app_version);
        for section in &self.sections {
            builder.records(
                &section.name,
                section.version,
                &section.data,
                section.stride.max(1),
                compression,
            )?;
        }
        Ok(builder.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: [u8; 4] = *b"TEST";

    /// A table of 12-byte records that look like real ones: an id, a
    /// slowly varying value and flags.
    fn records(count: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        for index in 0..count {
            bytes.extend_from_slice(&index.to_le_bytes());
            bytes.extend_from_slice(&(1000 + index / 3).to_le_bytes());
            bytes.extend_from_slice(&[(index % 5) as u8, 0, 0xFF, 0]);
        }
        bytes
    }

    fn sample() -> Vec<u8> {
        let mut builder = SaveBuilder::new(TAG, 3);
        builder
            .section("meta", 1, b"{\"day\": 12}", Compression::None)
            .unwrap()
            .section("world", 2, &b"terrain ".repeat(400), Compression::Lz4)
            .unwrap()
            .records("units", 5, &records(2000), 12, Compression::Lz4)
            .unwrap()
            .section("empty", 1, b"", Compression::Lz4)
            .unwrap()
            .section(
                "noise",
                1,
                &[0x5A, 0x13, 0xC7, 0x9E, 0x01],
                Compression::Lz4,
            )
            .unwrap();
        builder.finish()
    }

    #[test]
    fn a_save_loads_exactly_as_written() {
        let bytes = sample();
        let file = SaveFile::parse(&bytes, &Limits::default()).expect("a file this crate wrote");
        assert_eq!((file.app_tag(), file.app_version()), (TAG, 3));
        let names: Vec<&str> = file.sections().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["meta", "world", "units", "empty", "noise"]);
        assert_eq!(file.require("meta").unwrap().data, b"{\"day\": 12}");
        assert_eq!(file.require("world").unwrap().data, b"terrain ".repeat(400));
        let units = file.require("units").unwrap();
        assert_eq!((units.version, units.stride), (5, 12));
        assert_eq!(units.data, records(2000));
        assert_eq!(file.require("empty").unwrap().data, b"");
        assert!(matches!(
            file.require("absent"),
            Err(SaveError::MissingSection { .. })
        ));
        assert!(file.expect_app(*b"ELSE").is_err());

        // Compression is real, column storage beats plain storage, and
        // data that does not shrink is stored as it is.
        let view = SaveView::open(&bytes, &Limits::default()).unwrap();
        let world = view.entry("world").unwrap();
        assert!(world.is_compressed() && world.stored_len < world.raw_len / 10);
        let units = view.entry("units").unwrap();
        let mut plain = Vec::new();
        lz4::compress(&records(2000), &mut plain);
        assert!(units.stored_len < plain.len() as u64);
        assert!(!view.entry("noise").unwrap().is_compressed());
        assert_eq!(view.decode("meta").unwrap(), b"{\"day\": 12}");

        // Re-encoding a parsed file gives a file that parses equal, and
        // the thorough search gives a smaller one that does too.
        let again = file.encode(Compression::Lz4).unwrap();
        assert_eq!(SaveFile::parse(&again, &Limits::default()).unwrap(), file);
        let dense = file.encode(Compression::Lz4High).unwrap();
        assert_eq!(SaveFile::parse(&dense, &Limits::default()).unwrap(), file);
        assert!(dense.len() <= again.len());
    }

    #[test]
    fn every_truncation_and_every_flipped_bit_is_refused() {
        let bytes = sample();
        let limits = Limits::default();
        for cut in 0..bytes.len() {
            assert!(
                SaveFile::parse(&bytes[..cut], &limits).is_err(),
                "a file cut to {cut} bytes was accepted"
            );
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(matches!(
            SaveFile::parse(&longer, &limits),
            Err(SaveError::TrailingBytes { count: 1 })
        ));
        for index in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[index] ^= 0x10;
            assert!(
                SaveFile::parse(&damaged, &limits).is_err(),
                "a flipped bit at byte {index} was accepted"
            );
        }
        assert!(matches!(
            SaveFile::parse(
                b"not a save at all, just some text.....................",
                &limits
            ),
            Err(SaveError::BadMagic)
        ));
        assert!(matches!(
            SaveFile::parse(&bytes[..20], &limits),
            Err(SaveError::Truncated { .. })
        ));
    }

    #[test]
    fn limits_and_bad_arguments_are_refused_by_name() {
        let bytes = sample();
        let tight = Limits {
            max_section_bytes: 1000,
            ..Limits::default()
        };
        assert!(matches!(
            SaveView::open(&bytes, &tight),
            Err(SaveError::LimitExceeded { .. })
        ));
        let few = Limits {
            max_sections: 2,
            ..Limits::default()
        };
        assert!(matches!(
            SaveView::open(&bytes, &few),
            Err(SaveError::LimitExceeded { .. })
        ));

        let mut builder = SaveBuilder::new(TAG, 1);
        builder.section("a", 1, b"x", Compression::None).unwrap();
        assert!(matches!(
            builder.section("a", 1, b"y", Compression::None),
            Err(SaveError::DuplicateSection { .. })
        ));
        assert!(matches!(
            builder.section("", 1, b"y", Compression::None),
            Err(SaveError::InvalidSectionName { .. })
        ));
        assert!(matches!(
            builder.records("r", 1, &[0; 10], 4, Compression::Lz4),
            Err(SaveError::InvalidStride { .. })
        ));
        assert!(matches!(
            builder.records("r", 1, &[0; 8], 0, Compression::Lz4),
            Err(SaveError::InvalidStride { .. })
        ));
        assert_eq!(builder.section_count(), 1);

        // Columns and back, including a stride that does not divide a
        // round number.
        for stride in [1_usize, 2, 3, 7, 12] {
            let data: Vec<u8> = (0..stride * 11)
                .map(|i| (i * 31).to_le_bytes()[0])
                .collect();
            let mut columns = Vec::new();
            to_columns(&data, stride, &mut columns);
            assert_eq!(from_columns(&columns, stride), data, "stride {stride}");
        }
    }

    /// Recompute the three checksums after a test has tampered with a
    /// file, so the tampering reaches the checks behind them.
    fn reseal(bytes: &mut [u8]) {
        let table_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
        // A table length the tampering pushed past the file has no
        // checksum to repair; the reader refuses it on its own.
        if let Some(table) = bytes.get(HEADER_LEN..HEADER_LEN.saturating_add(table_len)) {
            let table_crc = crc32(table);
            bytes[28..32].copy_from_slice(&table_crc.to_le_bytes());
        }
        let header_crc = crc32(&bytes[..44]);
        bytes[44..48].copy_from_slice(&header_crc.to_le_bytes());
        let end = bytes.len() - TRAILER_LEN;
        let hash = hash64(&bytes[..end], 0);
        bytes[end..].copy_from_slice(&hash.to_le_bytes());
    }

    /// Thousands of files, each damaged at random and then sealed again
    /// so that every checksum agrees: each one is refused or loads, and
    /// none panics or loads more than the limits allow.
    #[test]
    fn randomly_damaged_and_resealed_files_never_panic() {
        let good = sample();
        let limits = Limits {
            max_section_bytes: 1 << 20,
            max_total_bytes: 1 << 21,
            ..Limits::default()
        };
        let mut state = 0xA076_1D64_78BD_642F_u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % (1 << 20)).unwrap() % bound
        };
        let (mut accepted, mut refused) = (0, 0);
        for _ in 0..1200 {
            let mut bytes = good.clone();
            for _ in 0..=next(3) {
                // Mostly the header and table, where one byte changes
                // what the rest of the file is taken to mean.
                let at = if next(4) == 0 {
                    next(bytes.len())
                } else {
                    8 + next(HEADER_LEN + 200 - 8)
                };
                bytes[at] = [0, 1, 0x7F, 0x80, 0xFF, bytes[at] ^ 1][next(6)];
            }
            reseal(&mut bytes);
            match SaveFile::parse(&bytes, &limits) {
                Ok(file) => {
                    accepted += 1;
                    let total: usize = file.sections().iter().map(|s| s.data.len()).sum();
                    assert!(total <= limits.max_total_bytes);
                }
                Err(_) => refused += 1,
            }
        }
        assert!(refused > accepted, "{refused} refused, {accepted} accepted");
    }

    /// The checksums catch accidents. Someone who edits a file and then
    /// repairs every checksum gets past them, and must still be stopped
    /// by the checks on what the file says about itself.
    #[test]
    fn a_well_sealed_file_with_hostile_contents_is_still_refused() {
        // One compressed section named "w": its table entry starts at
        // byte 48, and these are the offsets of the entry's fields.
        const CODEC: usize = 54;
        const STRIDE: usize = 55;
        const OFFSET: usize = 59;
        const STORED: usize = 67;
        const RAW: usize = 75;
        const CRC: usize = 83;
        const PAYLOAD: usize = 87;
        let mut builder = SaveBuilder::new(TAG, 1);
        builder
            .section("w", 1, &b"abcdefgh".repeat(100), Compression::Lz4)
            .unwrap();
        let good = builder.finish();
        let limits = Limits::default();
        let mut untouched = good.clone();
        reseal(&mut untouched);
        assert_eq!(untouched, good, "resealing an intact file changes nothing");

        let tampered = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = good.clone();
            edit(&mut bytes);
            reseal(&mut bytes);
            SaveFile::parse(&bytes, &limits).expect_err("hostile contents")
        };
        // Compressed bytes that do not decode, and a declared length
        // the block does not reach.
        assert!(matches!(
            tampered(&|b| b[PAYLOAD] = 0xFF),
            SaveError::Lz4 { .. } | SaveError::SectionChecksum { .. }
        ));
        assert!(matches!(tampered(&|b| b[RAW] ^= 1), SaveError::Lz4 { .. }));
        // A declared length beyond anything the stored bytes could
        // expand to, and one beyond the caller's limit: both refused
        // before any memory is reserved for them.
        assert!(matches!(
            tampered(&|b| b[RAW + 2] = 1),
            SaveError::MalformedTable { .. }
        ));
        assert!(matches!(
            tampered(&|b| b[RAW + 5] = 1),
            SaveError::LimitExceeded { .. }
        ));
        // A wrong checksum over bytes that decode perfectly well.
        assert!(matches!(
            tampered(&|b| b[CRC] ^= 1),
            SaveError::SectionChecksum { .. }
        ));
        // A table that contradicts the file's layout or itself.
        for edit in [
            &(|b: &mut Vec<u8>| b[OFFSET] += 1) as &dyn Fn(&mut Vec<u8>),
            &|b| b[STORED] += 1,
            &|b| b[CODEC] = 9,
            &|b| b[CODEC] = 0,
            &|b| b[20] = 200,
        ] {
            assert!(matches!(tampered(edit), SaveError::MalformedTable { .. }));
        }
        assert!(matches!(
            tampered(&|b| b[STRIDE] = 0),
            SaveError::InvalidStride { .. }
        ));
        assert!(matches!(
            tampered(&|b| b[8] = 2),
            SaveError::UnsupportedContainer { version: 2 }
        ));
        assert!(matches!(
            tampered(&|b| b[49] = 0x07),
            SaveError::InvalidSectionName { .. }
        ));
    }

    /// One table row, as the file spells it.
    fn row(table: &mut Writer, name: &str, offset: u64, stored: u64, raw: u64) {
        table.str(name);
        table.u32(1);
        table.u8(CODEC_NONE);
        table.u32(1);
        table.u64(offset);
        table.u64(stored);
        table.u64(raw);
        table.u32(0);
    }

    fn read(
        table: &Writer,
        count: usize,
        end: usize,
        limits: &Limits,
    ) -> Result<Vec<Entry>, SaveError> {
        SaveView::read_table(table.as_bytes(), count, 100, end, limits)
    }

    #[test]
    fn a_table_is_held_to_its_own_layout() {
        let limits = Limits::default();
        let mut one = Writer::new();
        row(&mut one, "a", 100, 4, 4);
        assert_eq!(read(&one, 1, 104, &limits).unwrap().len(), 1);
        assert!(matches!(
            read(&one, 1, 110, &limits),
            Err(SaveError::MalformedTable {
                reason: "bytes are left over after the last section"
            })
        ));
        assert!(matches!(
            read(&one, 1, 102, &limits),
            Err(SaveError::MalformedTable {
                reason: "a section runs past the end of the file"
            })
        ));

        let mut twice = Writer::new();
        row(&mut twice, "a", 100, 4, 4);
        row(&mut twice, "a", 104, 4, 4);
        assert!(matches!(
            read(&twice, 2, 108, &limits),
            Err(SaveError::DuplicateSection { name }) if name == "a"
        ));

        let mut pair = Writer::new();
        row(&mut pair, "a", 100, 10, 10);
        row(&mut pair, "b", 110, 10, 10);
        let total = Limits {
            max_sections: 8,
            max_section_bytes: 10,
            max_total_bytes: 15,
        };
        assert!(matches!(
            read(&pair, 2, 120, &total),
            Err(SaveError::LimitExceeded {
                what: "the total size",
                limit: 15,
                found: 20
            })
        ));
    }

    /// A header for a file `file_len` bytes long, nothing else sound.
    fn header(file_len: u64, table_crc: u32) -> Header {
        Header {
            app_tag: TAG,
            app_version: 1,
            section_count: 0,
            table_len: 0,
            table_crc,
            file_len,
        }
    }

    #[test]
    fn a_header_too_small_for_a_trailer_or_with_a_wrong_table_sum_is_refused() {
        let tiny = header(10, 0);
        assert!(matches!(
            tiny.check_len(10),
            Err(SaveError::MalformedTable {
                reason: "the file is too short to hold its trailer"
            })
        ));
        assert!(matches!(
            header(56, 1).entries(&[], &Limits::default()),
            Err(SaveError::TableChecksum)
        ));
        assert_eq!(
            header(56, 0).entries(&[], &Limits::default()).unwrap(),
            Vec::<Entry>::new()
        );
    }

    #[test]
    fn copying_a_stored_section_twice_is_refused() {
        let bytes = sample();
        let view = SaveView::open(&bytes, &Limits::default()).unwrap();
        let entry = view.entry("meta").unwrap();
        let mut builder = SaveBuilder::new(TAG, 3);
        builder.push_stored(&view, entry).unwrap();
        assert!(matches!(
            builder.push_stored(&view, entry),
            Err(SaveError::DuplicateSection { name }) if name == "meta"
        ));
    }

    #[test]
    fn decoding_names_a_missing_section_and_refuses_misread_bytes() {
        let bytes = sample();
        let view = SaveView::open(&bytes, &Limits::default()).unwrap();
        assert!(matches!(
            view.decode("absent"),
            Err(SaveError::MissingSection { name }) if name == "absent"
        ));
        let entry = view.entry("meta").unwrap();
        assert!(matches!(
            entry.decode_stored(b"short"),
            Err(SaveError::MalformedTable {
                reason: "a section runs past the end of the file"
            })
        ));
        assert_eq!(entry.decode_stored(b"{\"day\": 12}").unwrap().len(), 11);
    }

    #[test]
    fn a_parsed_file_can_be_edited_section_by_section() {
        let bytes = sample();
        let mut file = SaveFile::parse(&bytes, &Limits::default()).unwrap();
        file.expect_app(TAG).unwrap();
        file.insert("meta", 9, b"new".to_vec()).unwrap();
        let meta = file.require("meta").unwrap();
        assert_eq!(
            (meta.version, meta.stride, meta.data.as_slice()),
            (9, 1, &b"new"[..])
        );
        assert_eq!(file.sections().len(), 5);
        let removed = file.remove("world").unwrap();
        assert_eq!(removed.name, "world");
        assert!(file.remove("world").is_none());
        assert_eq!(file.sections().len(), 4);
        assert!(matches!(
            file.rename("meta", "units"),
            Err(SaveError::DuplicateSection { name }) if name == "units"
        ));
        assert!(file.rename("meta", "meta").unwrap());
        assert!(!file.rename("nothing", "other").unwrap());
    }
}
