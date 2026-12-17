//! Save files: versioned binary sections, compression, checksums and
//! atomic writes.
//!
//! The layers, from the bytes up:
//!
//! - [`hash`] — CRC-32 and a 64-bit hash.
//! - [`lz4`] — the LZ4 block format: a compressor, and a decompressor
//!   hardened against hostile input.
//! - [`binary`] — explicit little-endian [`binary::Writer`] and
//!   [`binary::Reader`]: fixed-width primitives, variable-length
//!   integers, strings, arrays, fixed-point values, and length-prefixed
//!   records that let a format grow.
//! - [`binary::Encode`] / [`binary::Decode`] — teach a type to write and
//!   read itself once; options, vectors, arrays, tuples and maps of it
//!   then work with [`binary::Writer::put`] and [`binary::Reader::get`].
//! - the container — [`SaveBuilder`] writes and [`SaveFile`] /
//!   [`SaveView`] read a file of named, versioned, individually
//!   compressed and checksummed sections.
//! - [`Migrations`] — steps that bring an old save up to date.
//! - [`AtomicFile`] — write-temporary-then-rename with rotating backups,
//!   and loading the newest copy that validates.
//! - [`SlotStore`] — a directory of save slots with menu metadata and a
//!   thumbnail.
//! - [`Journal`] — an append-only autosave log with compaction.
//! - [`Settings`] — a typed settings store persisted as JSON.
//!
//! # Contract
//!
//! - **A save loads exactly as written or is refused.** Every byte of a
//!   container is covered by a checksum, the refusal names what was
//!   wrong, and nothing is ever returned from a file that is wrong
//!   anywhere.
//! - **A save is never half written.** Files are replaced by rename
//!   after the new content has been forced to the device; a crash leaves
//!   the previous copy, and loading falls back to it — and says so: the
//!   load reports which copy it used and why each newer one was refused.
//! - **A save its reader would refuse is never written.**
//!   [`SaveBuilder::finish_within`] and [`SlotStore`] hold a file to the
//!   same [`Limits`] the reader applies, and the slot store opens the
//!   finished bytes before they replace anything.
//! - **Input is hostile until verified.** No read panics, runs past its
//!   data, or allocates from a length a file merely declares: declared
//!   sizes are checked against [`Limits`] and against what the bytes
//!   could possibly hold before any memory is reserved.
//! - **The bytes-level modules never touch a file**, read no clock and
//!   keep no global state; only [`AtomicFile`], [`SlotStore`],
//!   [`Journal`] and [`Settings::save`] / [`Settings::load`] reach the
//!   filesystem, and only through `renew_platform::fs`.
//! - **Byte order is explicit.** Everything is little-endian on every
//!   machine; nothing depends on struct layout.
//!
//! # Example
//!
//! ```
//! use renew_save::binary::Writer;
//! use renew_save::{Compression, Limits, SaveBuilder, SaveFile};
//!
//! // Write.
//! let mut player = Writer::new();
//! player.str("Ada");
//! player.var_u64(1200);
//! let mut save = SaveBuilder::new(*b"DEMO", 1);
//! save.section("player", 1, player.as_bytes(), Compression::Lz4)?;
//! let bytes = save.finish_within(&Limits::default())?;
//!
//! // Read: verified in full before anything is handed back.
//! let file = SaveFile::parse(&bytes, &Limits::default())?;
//! file.expect_app(*b"DEMO")?;
//! let mut reader = file.reader("player")?;
//! assert_eq!(reader.str()?, "Ada");
//! assert_eq!(reader.var_u64()?, 1200);
//!
//! // One flipped bit anywhere and the file is refused.
//! let mut damaged = bytes.clone();
//! damaged[bytes.len() / 2] ^= 1;
//! assert!(SaveFile::parse(&damaged, &Limits::default()).is_err());
//! # Ok::<(), renew_save::SaveError>(())
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod atomic;
pub mod binary;
mod codec;
mod container;
mod error;
pub mod hash;
mod journal;
pub mod lz4;
mod migrate;
mod settings;
mod slots;

pub use atomic::{AtomicFile, Loaded, MAX_BACKUPS, Parsed, Prepared, Refusal, Source, Stamp};
pub use container::{
    Compression, Entry, Limits, MAX_SECTION_NAME, SaveBuilder, SaveFile, SaveView, Section,
};
pub use error::SaveError;
pub use journal::{Journal, JournalRecord, MAX_PAYLOAD, Replay};
pub use migrate::Migrations;
pub use settings::{ListenerId, LoadReport, Setting, Settings};
pub use slots::{
    GENERATION_SECTION, MAX_ROLLING, META_SECTION, SlotHealth, SlotInfo, SlotLoad, SlotMeta,
    SlotStore, THUMBNAIL_SECTION,
};
