//! Save slots: a directory of saves, each with metadata for a menu.
//!
//! A slot is one container file, `<slot>.sav`, written atomically with
//! backups. Three reserved sections ride along with the caller's own:
//! `slot.meta` (whatever the caller wants a load menu to show — a play
//! time, a chapter name — in any encoding it likes), `slot.thumb` (an
//! encoded image) and `slot.gen` (the save's write sequence and the hash
//! of the file it was written to replace). [`SlotStore::list`] reads
//! only the header, the section table, the trailer and those sections of
//! each slot — each verified by its own checksum — so listing costs the
//! same for a 100 MB save as for a 100 KB one. Loading verifies
//! everything.
//!
//! Which copy of a slot is current — the file, a temporary left by an
//! interrupted save, or a backup — is decided by those stamps, by the
//! rules in [`AtomicFile`]'s documentation: a save another program put
//! in place (a cloud download, a restored file) is never overridden by
//! a leftover temporary, and the next save never deletes it.
//!
//! A save is checked against the store's [`Limits`] and opened as the
//! reader will open it *before* it replaces anything, so `save`
//! returning `Ok` means `load` will return that save.

use crate::atomic::{AtomicFile, Budget, Refusal, Source, Stamp, choose};
use crate::binary::Reader;
use crate::container::{
    Compression, HEADER_BYTES, Header, Limits, SaveBuilder, SaveFile, SaveView, TRAILER_BYTES,
};
use crate::error::SaveError;
use renew_platform::fs::{self, FsError};
use std::path::{Path, PathBuf};

/// The reserved section holding a slot's menu metadata.
pub const META_SECTION: &str = "slot.meta";
/// The reserved section holding a slot's thumbnail image.
pub const THUMBNAIL_SECTION: &str = "slot.thumb";
/// The reserved section holding a slot save's write sequence and the
/// hash of the file it was written to replace (two little-endian
/// `u64`s), which decide between the copies of a slot.
pub const GENERATION_SECTION: &str = "slot.gen";
/// The largest rolling set [`SlotStore::rolling_slot`] manages.
pub const MAX_ROLLING: u32 = 999;
/// The file extension of a slot.
const EXTENSION: &str = ".sav";

/// What a load menu shows for a slot, supplied by the caller on save.
#[derive(Clone, Copy, Debug, Default)]
pub struct SlotMeta<'a> {
    /// Caller-defined description of the save (JSON, a binary record,
    /// plain text — this crate does not look inside).
    pub metadata: &'a [u8],
    /// An encoded image, or empty for none.
    pub thumbnail: &'a [u8],
}

/// Whether a slot's newest copy could be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotHealth {
    /// The slot's own file is intact.
    Ok,
    /// The slot's file was missing or damaged and an older copy stands
    /// in for it: recent progress may be missing.
    Recovered,
    /// No copy of the slot can be read.
    Corrupt,
}

/// What [`SlotStore::load_detailed`] found.
#[derive(Debug)]
pub struct SlotLoad {
    /// The save, fully verified and decoded.
    pub file: SaveFile,
    /// Which copy it came from.
    pub source: Source,
    /// Every newer copy that exists and was refused, newest first, with
    /// the reason. Non-empty means the player may be missing recent
    /// progress and should be told.
    pub refused: Vec<Refusal>,
}

/// What [`SlotStore::list`] reads of one copy.
struct Peek {
    stamp: Stamp,
    metadata: Vec<u8>,
    thumbnail: Vec<u8>,
    len: u64,
}

/// The two numbers of a generation section.
fn generation_bytes(sequence: u64, parent: u64) -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    bytes[..8].copy_from_slice(&sequence.to_le_bytes());
    bytes[8..].copy_from_slice(&parent.to_le_bytes());
    bytes
}

/// Read a generation section: (sequence, parent).
fn generation_from(bytes: &[u8]) -> Result<(u64, u64), SaveError> {
    let mut reader = Reader::new(bytes);
    let sequence = reader.u64()?;
    let parent = reader.u64()?;
    reader.finish()?;
    Ok((sequence, parent))
}

/// The stamp of an opened slot file: its application version, the
/// sequence and parent its generation section records (0 and 0 for a
/// file written before slots recorded them), and its own hash.
fn stamp_of(view: &SaveView<'_>) -> Result<Stamp, SaveError> {
    let (sequence, parent) = if view.entry(GENERATION_SECTION).is_some() {
        generation_from(&view.decode(GENERATION_SECTION)?)?
    } else {
        (0, 0)
    };
    Ok(Stamp {
        version: view.app_version(),
        sequence,
        fingerprint: view.file_hash(),
        parent,
    })
}

/// One slot, as a load menu needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotInfo {
    /// The slot's name.
    pub slot: String,
    /// The application format version the usable copy was written at.
    pub app_version: u32,
    /// The caller's metadata, as saved.
    pub metadata: Vec<u8>,
    /// The thumbnail, as saved (empty for none).
    pub thumbnail: Vec<u8>,
    /// When the usable copy was last modified, nanoseconds since the
    /// Unix epoch (0 where unknown).
    pub modified_ns: u64,
    /// Size of the usable copy, in bytes.
    pub len: u64,
    /// Which copy the information came from.
    pub source: Source,
    /// Whether the slot is intact, recovered or unreadable.
    pub health: SlotHealth,
}

/// A directory of save slots belonging to one application.
///
/// Every save is stamped (the reserved [`GENERATION_SECTION`]) as the
/// successor of the copy it replaces, and which copy of a slot is
/// current — its file, a temporary an interrupted save left, or a
/// backup — is decided by those stamps, by the rules on [`AtomicFile`]:
/// a save another program put in place (a cloud download, a restored
/// file) is never overridden by a leftover temporary, and the next save
/// keeps it as its backup.
#[derive(Clone, Debug)]
pub struct SlotStore {
    dir: PathBuf,
    app_tag: [u8; 4],
    backups: u32,
    limits: Limits,
}

/// Whether `name` is safe as a file name on every supported system:
/// 1 to 64 lowercase ASCII letters, digits, `_` or `-`, and not a device
/// name. Lowercase only, so a name means the same file on a
/// case-insensitive file system (Windows, macOS) as on a case-sensitive
/// one: `Auto` and `auto` cannot be one slot on one machine and two on
/// another.
fn valid_slot_name(name: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        })
        && !RESERVED
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(name))
}

impl SlotStore {
    /// The slots in `dir` for the application identified by `app_tag`,
    /// each keeping `backups` older generations.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, app_tag: [u8; 4], backups: u32) -> Self {
        Self {
            dir: dir.into(),
            app_tag,
            backups,
            limits: Limits::default(),
        }
    }

    /// Replace the size limits applied when reading slots — and when
    /// writing them: a save over these limits is refused by
    /// [`save`](Self::save) rather than written and then refused by
    /// [`load`](Self::load).
    #[must_use]
    pub const fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The most bytes a slot file may occupy on disk and still be read.
    const fn file_limit(&self) -> usize {
        self.limits.max_file_bytes()
    }

    fn file(&self, slot: &str) -> Result<AtomicFile, SaveError> {
        if valid_slot_name(slot) {
            Ok(AtomicFile::new(
                self.dir.join(format!("{slot}{EXTENSION}")),
                self.backups,
            ))
        } else {
            Err(SaveError::InvalidSlotName {
                name: slot.to_owned(),
            })
        }
    }

    /// `bytes` fully verified and decoded as a save of this
    /// application, with its stamp.
    fn parse(&self, bytes: &[u8]) -> Result<(SaveFile, Stamp), SaveError> {
        let view = SaveView::open(bytes, &self.limits)?;
        view.expect_app(self.app_tag)?;
        let stamp = stamp_of(&view)?;
        Ok((SaveFile::from_view(&view)?, stamp))
    }

    /// The stamp of `bytes` if they are a save of this application whose
    /// framing and whole-file hash verify (every byte is covered; only
    /// the generation section is decoded).
    fn framed_stamp(&self, bytes: &[u8]) -> Option<Stamp> {
        let view = SaveView::open(bytes, &self.limits).ok()?;
        (view.app_tag() == self.app_tag)
            .then(|| stamp_of(&view).ok())
            .flatten()
    }

    /// Write `save` to `slot`, with `meta` for the load menu.
    ///
    /// The previous contents of the slot become its first backup,
    /// unless they were already damaged.
    ///
    /// A slot that holds an intact save from a **newer** application
    /// version is not replaced: a player who ran a newer build and went
    /// back to an older one would otherwise lose the newer save to the
    /// first autosave. Use [`overwrite`](Self::overwrite) once the
    /// player has agreed to that.
    ///
    /// Nothing on disk changes unless the new save is one
    /// [`load`](Self::load) will accept: it is checked against the
    /// store's [`Limits`] (the caller's sections plus the three reserved
    /// ones) and opened as a reader would open it first.
    ///
    /// The save is stamped as the successor of the slot's current copy —
    /// the one [`load`](Self::load) returns — and that copy, if it is a
    /// temporary left by an interrupted save, is first moved into place.
    ///
    /// # Errors
    ///
    /// [`SaveError::NewerVersion`] as described,
    /// [`SaveError::LimitExceeded`] for a save over the store's limits,
    /// [`SaveError::WrongApp`] for a builder made for another
    /// application tag, [`SaveError::InvalidSlotName`],
    /// [`SaveError::DuplicateSection`] if `save` already uses a reserved
    /// section name, and [`SaveError::Fs`].
    pub fn save(
        &self,
        slot: &str,
        meta: &SlotMeta<'_>,
        save: SaveBuilder,
    ) -> Result<(), SaveError> {
        self.write_slot(slot, meta, save, true)
    }

    /// [`save`](Self::save) without the guard: replaces the slot even if
    /// it holds a save from a newer application version (which still
    /// becomes the slot's first backup).
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save), except [`SaveError::NewerVersion`].
    pub fn overwrite(
        &self,
        slot: &str,
        meta: &SlotMeta<'_>,
        save: SaveBuilder,
    ) -> Result<(), SaveError> {
        self.write_slot(slot, meta, save, false)
    }

    /// Write an already decoded `file` — one that was loaded and then
    /// changed or migrated — to `slot`, every section with
    /// `compression`.
    ///
    /// The slot's own metadata and thumbnail sections in `file`, if it
    /// came from a slot, are replaced by `meta`. The guard of
    /// [`save`](Self::save) against replacing a newer save applies.
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save).
    pub fn save_file(
        &self,
        slot: &str,
        meta: &SlotMeta<'_>,
        file: &SaveFile,
        compression: Compression,
    ) -> Result<(), SaveError> {
        let mut builder = SaveBuilder::new(file.app_tag(), file.app_version());
        for section in file.sections() {
            if ![META_SECTION, THUMBNAIL_SECTION, GENERATION_SECTION]
                .contains(&section.name.as_str())
            {
                builder.records(
                    &section.name,
                    section.version,
                    &section.data,
                    section.stride.max(1),
                    compression,
                )?;
            }
        }
        self.write_slot(slot, meta, builder, true)
    }

    fn write_slot(
        &self,
        slot: &str,
        meta: &SlotMeta<'_>,
        mut save: SaveBuilder,
        guard_newer: bool,
    ) -> Result<(), SaveError> {
        let file = self.file(slot)?;
        if save.app_tag() != self.app_tag {
            return Err(SaveError::WrongApp {
                found: save.app_tag(),
                wanted: self.app_tag,
            });
        }
        // Uncompressed: both are small or already compressed, and a
        // listing reads them from every slot.
        save.section(META_SECTION, 1, meta.metadata, Compression::None)?;
        save.section(THUMBNAIL_SECTION, 1, meta.thumbnail, Compression::None)?;
        self.commit(&file, save, guard_newer)
    }

    /// Stamp `save` as the successor of the slot's current copy and
    /// write it. Refused, with nothing on disk changed, when a newer
    /// application's save is current and `guard_newer` says so, and when
    /// the save is one [`load`](Self::load) would refuse.
    fn commit(
        &self,
        file: &AtomicFile,
        save: SaveBuilder,
        guard_newer: bool,
    ) -> Result<(), SaveError> {
        self.commit_until(file, save, guard_newer, &mut Budget::unlimited())
    }

    /// [`commit`](Self::commit), stopping after `budget` file-system
    /// steps (tests stand a crash there).
    fn commit_until(
        &self,
        file: &AtomicFile,
        mut save: SaveBuilder,
        guard_newer: bool,
        budget: &mut Budget,
    ) -> Result<(), SaveError> {
        if save.has_section(GENERATION_SECTION) {
            return Err(SaveError::DuplicateSection {
                name: GENERATION_SECTION.to_owned(),
            });
        }
        let version = save.app_version();
        // Which copy is current, judged by content: the framing and the
        // whole-file hash say a copy is intact without decompressing it.
        let prepared = file.prepare(self.file_limit(), |bytes| self.framed_stamp(bytes));
        if let Some(current) = prepared.current_version()
            && guard_newer
            && current > version
        {
            return Err(SaveError::NewerVersion {
                found: current,
                supported: version,
            });
        }
        save.section(
            GENERATION_SECTION,
            1,
            &generation_bytes(prepared.next_sequence, prepared.parent()),
            Compression::None,
        )?;
        // The new save must be one `load` accepts before it may replace
        // anything: the same limits, then the same framing checks.
        let bytes = save.finish_within(&self.limits)?;
        SaveView::open(&bytes, &self.limits)?;
        file.write_prepared_until(&bytes, &prepared, budget)
    }

    /// Load `slot`: the current copy, fully verified and decoded, and
    /// which copy that was. The current copy is decided by the saves'
    /// own stamps (see [`SlotStore`] and the rules on [`AtomicFile`]): the slot's
    /// file, or a temporary an interrupted save left that was written to
    /// replace it; when neither is intact, the most recent intact
    /// backup. Anything but [`Source::Primary`] or
    /// [`Source::Temporary`] means a backup stands in and recent
    /// progress may be missing; [`load_detailed`](Self::load_detailed)
    /// also says why the newer copies were refused.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSlotName`], [`SaveError::Missing`] for a slot
    /// that was never written, and [`SaveError::NoValidCopy`] when every
    /// copy is damaged or belongs to another application.
    pub fn load(&self, slot: &str) -> Result<(SaveFile, Source), SaveError> {
        self.load_detailed(slot)
            .map(|loaded| (loaded.file, loaded.source))
    }

    /// [`load`](Self::load), also answering every newer copy that was
    /// refused and why — for telling the player that a backup was used.
    /// Each copy is read and parsed once.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load).
    pub fn load_detailed(&self, slot: &str) -> Result<SlotLoad, SaveError> {
        let file = self.file(slot)?;
        let parsed = file.load_stamped(self.file_limit(), |bytes| self.parse(bytes))?;
        Ok(SlotLoad {
            file: parsed.value,
            source: parsed.source,
            refused: parsed.refused,
        })
    }

    /// Whether any copy of `slot` exists: the file, a backup, or a
    /// temporary left by an interrupted write that holds a whole save (a
    /// torn temporary from a first save that never completed does not
    /// count).
    #[must_use]
    pub fn exists(&self, slot: &str) -> bool {
        self.file(slot).is_ok_and(|file| {
            file.candidates().any(|(source, path)| {
                if source == Source::Temporary {
                    self.peek(&path).is_ok()
                } else {
                    fs::is_file(&path)
                }
            })
        })
    }

    /// Delete `slot`, its temporary and every backup — including backups
    /// beyond this store's count, left by a build that kept more.
    /// Answers whether anything was there.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSlotName`] and [`SaveError::Fs`].
    pub fn delete(&self, slot: &str) -> Result<bool, SaveError> {
        let mut any = self.file(slot)?.remove_all()?;
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries {
                if !entry.is_dir && Self::slot_of(&entry.name) == Some(slot) {
                    any |= fs::remove_file_if_exists(&self.dir.join(&entry.name))?;
                }
            }
        }
        Ok(any)
    }

    /// Copy `from` to `to` (for "save as" and for keeping a manual copy
    /// of an autosave). The current copy of `from` is verified in full
    /// and written to `to` atomically, its sections as they are stored
    /// (nothing is decompressed or compressed again), stamped as the
    /// successor of `to`'s current copy — which becomes `to`'s first
    /// backup, whatever its version.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load) for `from`, and [`SaveError::Fs`].
    pub fn copy(&self, from: &str, to: &str) -> Result<(), SaveError> {
        let source = self.file(from)?;
        let target = self.file(to)?;
        let loaded = source.load_stamped(self.file_limit(), |bytes| {
            let (_, stamp) = self.parse(bytes)?;
            Ok((bytes.to_vec(), stamp))
        })?;
        let view = SaveView::open(&loaded.value, &self.limits)?;
        let mut save = SaveBuilder::new(view.app_tag(), view.app_version());
        for entry in view.entries() {
            if entry.name != GENERATION_SECTION {
                save.push_stored(&view, entry)?;
            }
        }
        self.commit(&target, save, false)
    }

    /// The slot a rolling set of `keep` saves should be written to next.
    ///
    /// A rolling set is the slots `prefix-1` … `prefix-keep` used as a
    /// ring: the answer is the first of them that does not exist yet, or
    /// else the one modified longest ago. Saving to it always leaves the
    /// `keep - 1` most recent saves of the set in place — the usual
    /// arrangement for autosaves and quick saves, where one bad save
    /// must not be the only one.
    ///
    /// `keep` is taken as at least 1 and at most [`MAX_ROLLING`]: each
    /// slot of the set is looked at.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidSlotName`] if `prefix` does not make valid
    /// slot names.
    pub fn rolling_slot(&self, prefix: &str, keep: u32) -> Result<String, SaveError> {
        // The first name stands until a strictly older one is found.
        let mut oldest = (u64::MAX, format!("{prefix}-1"));
        for index in 1..=keep.clamp(1, MAX_ROLLING) {
            let name = format!("{prefix}-{index}");
            let file = self.file(&name)?;
            if !file.exists() {
                return Ok(name);
            }
            let modified = fs::modified_ns(file.path()).ok().flatten().unwrap_or(0);
            if modified < oldest.0 {
                oldest = (modified, name);
            }
        }
        Ok(oldest.1)
    }

    /// The name of the slot a directory entry belongs to, if it is a
    /// slot file, its temporary or one of its backups.
    fn slot_of(file_name: &str) -> Option<&str> {
        let (slot, suffix) = file_name.split_once(EXTENSION)?;
        let known_suffix = suffix.is_empty()
            || suffix == ".tmp"
            || suffix.strip_prefix(".bak").is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
            });
        (known_suffix && valid_slot_name(slot)).then_some(slot)
    }

    /// Every slot in the directory, most recently modified first.
    ///
    /// Each copy is checked as far as listing reads it: the header, the
    /// section table and the three reserved sections, each against its
    /// own checksum. The copy listed is the one [`load`](Self::load)
    /// would choose by the same stamps. A slot whose own file is damaged
    /// there is listed from its current intact copy and marked
    /// [`SlotHealth::Recovered`]; one
    /// with no intact copy is listed as [`SlotHealth::Corrupt`] with
    /// empty metadata, so a menu can show it rather than have it
    /// silently vanish. Damage elsewhere in a file is found by
    /// [`load`](Self::load), which falls back and says so. A slot whose
    /// only file is a torn temporary (its first save never completed) is
    /// not listed. A directory that does not exist yet lists as empty.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`] if the directory exists and cannot be read.
    pub fn list(&self) -> Result<Vec<SlotInfo>, SaveError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(fs::FsError::NotFound { .. }) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut slots: Vec<&str> = entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .filter_map(|entry| Self::slot_of(&entry.name))
            .collect();
        slots.sort_unstable();
        slots.dedup();

        let mut listed = Vec::with_capacity(slots.len());
        for slot in slots {
            listed.extend(self.describe(slot)?);
        }
        listed.sort_by(|a, b| {
            b.modified_ns
                .cmp(&a.modified_ns)
                .then_with(|| a.slot.cmp(&b.slot))
        });
        Ok(listed)
    }

    /// Read and verify what a listing shows of the copy at `path`: the
    /// header and table (each with its CRC-32), the three reserved
    /// sections (each with its own CRC-32) and the stored whole-file
    /// hash, without reading the rest.
    fn peek(&self, path: &Path) -> Result<Peek, SaveError> {
        let len = fs::file_size(path)?;
        let limit = self.file_limit();
        if len > limit as u64 {
            return Err(SaveError::LimitExceeded {
                what: "the file size",
                limit: limit as u64,
                found: len,
            });
        }
        let head = fs::read_range(path, 0, HEADER_BYTES.min(usize::try_from(len).unwrap_or(0)))?;
        let header = Header::parse(&head)?;
        header.check_len(len)?;
        if header.app_tag != self.app_tag {
            return Err(SaveError::WrongApp {
                found: header.app_tag,
                wanted: self.app_tag,
            });
        }
        let table_end = header.table_end(&self.limits)?;
        let table = fs::read_range(path, HEADER_BYTES as u64, table_end - HEADER_BYTES)?;
        let entries = header.entries(&table, &self.limits)?;
        let section = |name: &str| -> Result<Vec<u8>, SaveError> {
            let Some(entry) = entries.iter().find(|entry| entry.name == name) else {
                return Ok(Vec::new());
            };
            // `entries` checked every section against the file length.
            let stored_len = usize::try_from(entry.stored_len).unwrap_or(usize::MAX);
            entry.decode_stored(&fs::read_range(path, entry.offset(), stored_len)?)
        };
        let (sequence, parent) = if entries.iter().any(|entry| entry.name == GENERATION_SECTION) {
            generation_from(&section(GENERATION_SECTION)?)?
        } else {
            (0, 0)
        };
        // `check_len` held the file to at least a header and a trailer.
        let trailer = fs::read_range(path, len - TRAILER_BYTES as u64, TRAILER_BYTES)?;
        Ok(Peek {
            stamp: Stamp {
                version: header.app_version,
                sequence,
                fingerprint: Reader::new(&trailer).u64()?,
                parent,
            },
            metadata: section(META_SECTION)?,
            thumbnail: section(THUMBNAIL_SECTION)?,
            len,
        })
    }

    /// One slot for [`list`](Self::list); `None` for a slot whose only
    /// file is a torn temporary.
    fn describe(&self, slot: &str) -> Result<Option<SlotInfo>, SaveError> {
        let file = self.file(slot)?;
        let mut damaged = false;
        let mut seen: Vec<(Source, Option<Stamp>)> = Vec::new();
        // One entry per entry of `seen`; `None` where the copy was refused.
        let mut peeks: Vec<Option<(Source, PathBuf, Peek)>> = Vec::new();
        for (source, path) in file.candidates() {
            let primary_valid = seen
                .iter()
                .any(|&(seen, stamp)| seen == Source::Primary && stamp.is_some());
            if matches!(source, Source::Backup(_)) && primary_valid {
                break;
            }
            match self.peek(&path) {
                Ok(peek) => {
                    seen.push((source, Some(peek.stamp)));
                    peeks.push(Some((source, path, peek)));
                }
                Err(SaveError::Fs(FsError::NotFound { .. })) => {}
                Err(_) => {
                    seen.push((source, None));
                    peeks.push(None);
                    damaged |= source != Source::Temporary;
                }
            }
        }
        let chosen = choose(&seen)
            .and_then(|index| peeks.into_iter().nth(index))
            .flatten();
        if let Some((source, path, peek)) = chosen {
            return Ok(Some(SlotInfo {
                slot: slot.to_owned(),
                app_version: peek.stamp.version,
                metadata: peek.metadata,
                thumbnail: peek.thumbnail,
                modified_ns: fs::modified_ns(&path).ok().flatten().unwrap_or(0),
                len: peek.len,
                source,
                health: match source {
                    Source::Primary | Source::Temporary => SlotHealth::Ok,
                    Source::Backup(_) => SlotHealth::Recovered,
                },
            }));
        }
        Ok(damaged.then(|| SlotInfo {
            slot: slot.to_owned(),
            app_version: 0,
            metadata: Vec::new(),
            thumbnail: Vec::new(),
            modified_ns: fs::modified_ns(file.path()).ok().flatten().unwrap_or(0),
            len: 0,
            source: Source::Primary,
            health: SlotHealth::Corrupt,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::testing::Scratch;

    const TAG: [u8; 4] = *b"TEST";

    fn save_with(day: u32) -> SaveBuilder {
        let mut builder = SaveBuilder::new(TAG, 4);
        let world: Vec<u8> = (0..20_000_u32)
            .flat_map(|i| (i / 16 + day).to_le_bytes())
            .collect();
        builder
            .records("world", 1, &world, 4, Compression::Lz4)
            .unwrap();
        builder
            .section("day", 1, &day.to_le_bytes(), Compression::None)
            .unwrap();
        builder
    }

    fn day_of(file: &SaveFile) -> u32 {
        file.reader("day").unwrap().u32().unwrap()
    }

    #[test]
    fn a_slot_truncated_at_any_point_is_recovered_from_its_backup() {
        let scratch = Scratch::new("slots");
        let store = SlotStore::new(scratch.0.join("saves"), TAG, 2);
        assert_eq!(store.list().unwrap(), Vec::new());
        assert!(matches!(store.load("auto"), Err(SaveError::Missing { .. })));

        let meta = |text: &'static str| SlotMeta {
            metadata: text.as_bytes(),
            thumbnail: &[0x89, b'P', b'N', b'G'],
        };
        store.save("auto", &meta("day 1"), save_with(1)).unwrap();
        store.save("auto", &meta("day 2"), save_with(2)).unwrap();
        let (file, source) = store.load("auto").unwrap();
        assert_eq!((day_of(&file), source), (2, Source::Primary));
        assert_eq!(file.require(META_SECTION).unwrap().data, b"day 2");

        // Cut the newest save short at several points, as an
        // interrupted write on a filesystem without atomic rename
        // would: every time, the load falls back to day 1 whole.
        let primary = store.file("auto").unwrap();
        let whole = fs::read(primary.path()).unwrap();
        for cut in [
            0,
            1,
            47,
            48,
            100,
            whole.len() / 2,
            whole.len() - 9,
            whole.len() - 1,
        ] {
            fs::write(primary.path(), &whole[..cut]).unwrap();
            let (file, source) = store.load("auto").unwrap();
            assert_eq!(
                (day_of(&file), source),
                (1, Source::Backup(1)),
                "cut at {cut}"
            );
            let listed = store.list().unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].health, SlotHealth::Recovered);
            assert_eq!(listed[0].metadata, b"day 1");
        }
        // A flipped bit in the middle is caught the same way.
        let mut flipped = whole.clone();
        flipped[whole.len() / 2] ^= 0x04;
        fs::write(primary.path(), &flipped).unwrap();
        assert_eq!(store.load("auto").unwrap().1, Source::Backup(1));

        // Saving over the damaged file keeps the good backup in place.
        store.save("auto", &meta("day 3"), save_with(3)).unwrap();
        assert_eq!(day_of(&store.load("auto").unwrap().0), 3);
        fs::write(primary.path(), b"").unwrap();
        assert_eq!(day_of(&store.load("auto").unwrap().0), 1);

        // Every copy damaged: refused, and listed as corrupt.
        fs::write(&primary.backup_path(1), &whole[..60]).unwrap();
        assert!(matches!(
            store.load("auto"),
            Err(SaveError::NoValidCopy { .. })
        ));
        let listed = store.list().unwrap();
        assert_eq!(
            (listed[0].health, listed[0].metadata.len()),
            (SlotHealth::Corrupt, 0)
        );
    }

    #[test]
    fn slots_list_with_their_metadata_and_refuse_unsafe_names() {
        let scratch = Scratch::new("slot-list");
        let store = SlotStore::new(&scratch.0, TAG, 1);
        let meta = SlotMeta {
            metadata: br#"{"chapter": 3}"#,
            thumbnail: &[1, 2, 3],
        };
        store.save("slot-1", &meta, save_with(1)).unwrap();
        store
            .save("slot_2", &SlotMeta::default(), save_with(2))
            .unwrap();
        store.copy("slot-1", "manual").unwrap();
        // Files that are not slots are ignored.
        fs::write(&scratch.0.join("notes.txt"), b"hello").unwrap();
        fs::write(&scratch.0.join("bad name.sav"), b"hello").unwrap();

        let listed = store.list().unwrap();
        let mut names: Vec<&str> = listed.iter().map(|info| info.slot.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["manual", "slot-1", "slot_2"]);
        let first = listed.iter().find(|info| info.slot == "slot-1").unwrap();
        assert_eq!(first.metadata, br#"{"chapter": 3}"#);
        assert_eq!(first.thumbnail, [1, 2, 3]);
        assert_eq!((first.app_version, first.health), (4, SlotHealth::Ok));
        assert!(first.len > 0 && first.modified_ns > 0);
        // Newest first.
        assert!(
            listed
                .windows(2)
                .all(|pair| pair[0].modified_ns >= pair[1].modified_ns)
        );

        // Another application's save is not this application's slot.
        let other = SlotStore::new(&scratch.0, *b"ELSE", 1);
        assert!(matches!(
            other.load("slot-1"),
            Err(SaveError::NoValidCopy { .. })
        ));

        for bad in [
            "",
            "../up",
            "a/b",
            "a.b",
            "con",
            "LPT1",
            "Auto",
            "name with space",
            &"x".repeat(65),
        ] {
            assert!(
                matches!(store.load(bad), Err(SaveError::InvalidSlotName { .. })),
                "{bad:?}"
            );
            assert!(!store.exists(bad));
        }
        let mut reserved = save_with(1);
        reserved
            .section(META_SECTION, 1, b"mine", Compression::None)
            .unwrap();
        assert!(matches!(
            store.save("clash", &meta, reserved),
            Err(SaveError::DuplicateSection { .. })
        ));

        // A rolling set fills its free slots first, then reuses the oldest.
        for expected in ["auto-1", "auto-2", "auto-3"] {
            let next = store.rolling_slot("auto", 3).unwrap();
            assert_eq!(next, expected);
            store.save(&next, &meta, save_with(9)).unwrap();
        }
        let reused = store.rolling_slot("auto", 3).unwrap();
        let oldest = ["auto-1", "auto-2", "auto-3"]
            .into_iter()
            .min_by_key(|slot| fs::modified_ns(store.file(slot).unwrap().path()).unwrap())
            .unwrap();
        assert_eq!(reused, oldest);
        assert!(store.rolling_slot("bad name", 3).is_err());
        for slot in ["auto-1", "auto-2", "auto-3"] {
            store.delete(slot).unwrap();
        }

        // A save from a newer build is not silently replaced by an
        // older one.
        let older = || {
            let mut builder = SaveBuilder::new(TAG, 3);
            builder
                .section("day", 1, &[7, 0, 0, 0], Compression::None)
                .unwrap();
            builder
        };
        assert!(matches!(
            store.save("slot-1", &meta, older()),
            Err(SaveError::NewerVersion {
                found: 4,
                supported: 3
            })
        ));
        assert_eq!(store.load("slot-1").unwrap().0.app_version(), 4);
        store.overwrite("slot-1", &meta, older()).unwrap();
        assert_eq!(store.load("slot-1").unwrap().0.app_version(), 3);
        store.save("slot-1", &meta, save_with(1)).unwrap();

        assert!(store.exists("manual"));
        assert!(store.delete("manual").unwrap());
        assert!(!store.exists("manual"));
        assert_eq!(store.list().unwrap().len(), 2);
    }

    #[test]
    fn a_save_its_own_store_would_refuse_is_never_written() {
        let scratch = Scratch::new("slot-limits");
        let limits = Limits {
            max_sections: 8,
            max_section_bytes: 1024,
            max_total_bytes: 4096,
        };
        let store = SlotStore::new(&scratch.0, TAG, 2).with_limits(limits);
        let meta = SlotMeta::default();
        let sized = |len: usize, sections: usize| {
            let mut builder = SaveBuilder::new(TAG, 1);
            builder
                .section("big", 1, &vec![7; len], Compression::None)
                .unwrap();
            for index in 1..sections {
                builder
                    .section(&format!("s{index}"), 1, &[1], Compression::None)
                    .unwrap();
            }
            builder
        };

        // Too many sections once the three reserved ones are added.
        assert!(matches!(
            store.save("slot", &meta, sized(1, 6)),
            Err(SaveError::LimitExceeded {
                limit: 8,
                found: 9,
                ..
            })
        ));
        assert!(matches!(store.load("slot"), Err(SaveError::Missing { .. })));
        assert!(!store.exists("slot"));

        // At the section limit: saved and loaded. One byte over: refused,
        // and the previous save stays the slot's primary copy.
        store.save("slot", &meta, sized(1024, 1)).unwrap();
        assert!(matches!(
            store.save("slot", &meta, sized(1025, 1)),
            Err(SaveError::LimitExceeded {
                limit: 1024,
                found: 1025,
                ..
            })
        ));
        let loaded = store.load_detailed("slot").unwrap();
        assert_eq!(loaded.source, Source::Primary);
        assert!(loaded.refused.is_empty());
        assert_eq!(loaded.file.require("big").unwrap().data.len(), 1024);

        // Over the total: refused too.
        let mut total = SaveBuilder::new(TAG, 1);
        for index in 0..5 {
            total
                .section(&format!("t{index}"), 1, &[0; 1000], Compression::None)
                .unwrap();
        }
        assert!(matches!(
            store.save("slot", &meta, total),
            Err(SaveError::LimitExceeded { limit: 4096, .. })
        ));
        // A builder for another application would never load either.
        assert!(matches!(
            store.save("slot", &meta, SaveBuilder::new(*b"ELSE", 1)),
            Err(SaveError::WrongApp { .. })
        ));
        // The default limits hold for the default store as well: 4094
        // caller sections plus the three reserved ones is one too many.
        let defaults = SlotStore::new(scratch.0.join("defaults"), TAG, 1);
        let mut many = SaveBuilder::new(TAG, 1);
        for index in 0..4094 {
            many.section(&format!("c{index}"), 1, &[], Compression::None)
                .unwrap();
        }
        assert!(matches!(
            defaults.save("many", &meta, many),
            Err(SaveError::LimitExceeded {
                limit: 4096,
                found: 4097,
                ..
            })
        ));
    }

    #[test]
    fn a_load_that_falls_back_says_why_and_listing_reads_only_the_index() {
        let scratch = Scratch::new("slot-fallback");
        let store = SlotStore::new(&scratch.0, TAG, 2);
        let meta = SlotMeta {
            metadata: b"menu",
            thumbnail: &[9; 16],
        };
        store.save("auto", &meta, save_with(1)).unwrap();
        store.save("auto", &meta, save_with(2)).unwrap();
        // Damage the world section only: the index and the two listing
        // sections still verify, so the listing (which never reads the
        // world) shows the slot whole, while the load verifies every byte,
        // falls back and says why.
        let primary = store.file("auto").unwrap();
        let mut bytes = fs::read(primary.path()).unwrap();
        let (world, meta_at) = {
            let view = SaveView::open(&bytes, &Limits::default()).unwrap();
            let at = |name: &str| usize::try_from(view.entry(name).unwrap().offset()).unwrap();
            (at("world"), at(META_SECTION))
        };
        bytes[world + 10] ^= 0x20;
        fs::write(primary.path(), &bytes).unwrap();
        let listed = store.list().unwrap();
        assert_eq!(
            (listed[0].health, listed[0].metadata.as_slice()),
            (SlotHealth::Ok, &b"menu"[..])
        );
        assert_eq!(listed[0].thumbnail, [9; 16]);
        let loaded = store.load_detailed("auto").unwrap();
        assert_eq!(
            (day_of(&loaded.file), loaded.source),
            (1, Source::Backup(1))
        );
        assert_eq!(loaded.refused.len(), 1);
        assert_eq!(loaded.refused[0].source, Source::Primary);
        assert!(matches!(loaded.refused[0].error, SaveError::FileChecksum));
        // Damage inside the metadata section is seen by the listing.
        bytes[meta_at] ^= 0x01;
        fs::write(primary.path(), &bytes).unwrap();
        assert_eq!(store.list().unwrap()[0].health, SlotHealth::Recovered);
    }

    #[test]
    fn an_interrupted_save_is_kept_promoted_and_guarded() {
        let scratch = Scratch::new("slot-temporary");
        let store = SlotStore::new(&scratch.0, TAG, 2);
        let meta = SlotMeta::default();
        let file = store.file("auto").unwrap();

        // A first save that never completed: a torn temporary only.
        fs::write(&file.temporary_path(), b"RNWSAVE").unwrap();
        assert!(!store.exists("auto"));
        assert_eq!(store.list().unwrap().len(), 0);

        // Died between rotation and the final rename: no primary, the
        // newest save (from a newer build) only in the temporary.
        let mut newer = SaveBuilder::new(TAG, 5);
        newer
            .section("day", 1, &5_u32.to_le_bytes(), Compression::None)
            .unwrap();
        newer
            .section(META_SECTION, 1, &[], Compression::None)
            .unwrap();
        fs::write(&file.temporary_path(), &newer.finish()).unwrap();
        assert!(store.exists("auto"));
        assert_eq!(store.load("auto").unwrap().1, Source::Temporary);
        assert_eq!(store.list().unwrap()[0].app_version, 5);
        // An older build's save does not replace it: the guard sees the
        // save in the temporary, and the refused save changes nothing.
        assert!(matches!(
            store.save("auto", &meta, save_with(1)),
            Err(SaveError::NewerVersion {
                found: 5,
                supported: 4
            })
        ));
        assert_eq!(store.load("auto").unwrap().1, Source::Temporary);
        // Overwriting promotes it first, so it survives as the backup.
        store.overwrite("auto", &meta, save_with(1)).unwrap();
        assert!(!fs::is_file(&file.temporary_path()));
        assert_eq!(
            store.load("auto").unwrap().0.app_version(),
            4,
            "the newer save is now the first backup"
        );
        assert_eq!(
            SaveFile::parse(&fs::read(&file.backup_path(1)).unwrap(), &Limits::default())
                .unwrap()
                .app_version(),
            5
        );
    }

    fn day_meta(day: u32) -> String {
        format!("day {day}")
    }

    /// Save day `day` to `slot`, stopping after `steps` file-system
    /// steps (`None`: to the end).
    fn save_day(store: &SlotStore, slot: &str, day: u32, steps: Option<usize>) -> bool {
        let file = store.file(slot).unwrap();
        let text = day_meta(day);
        let mut save = save_with(day);
        save.section(META_SECTION, 1, text.as_bytes(), Compression::None)
            .unwrap();
        save.section(THUMBNAIL_SECTION, 1, &[], Compression::None)
            .unwrap();
        let mut budget = steps.map_or(Budget::unlimited(), Budget::steps);
        store.commit_until(&file, save, true, &mut budget).is_ok()
    }

    fn backup_day(store: &SlotStore, slot: &str, generation: u32) -> Option<u32> {
        let path = store.file(slot).unwrap().backup_path(generation);
        let bytes = fs::read(&path).ok()?;
        SaveFile::parse(&bytes, &Limits::default())
            .ok()
            .map(|file| day_of(&file))
    }

    #[test]
    fn a_save_put_in_place_by_another_program_is_never_lost_to_a_leftover_temporary() {
        let scratch = Scratch::new("slot-stale");
        let store = SlotStore::new(scratch.0.join("here"), TAG, 1);
        let file = store.file("auto").unwrap();
        // The reviewer's state: a complete temporary holding a day-1
        // save, and a newer day-9 save written in another directory put
        // in place as a cloud download would.
        assert!(save_day(&store, "auto", 1, None));
        fs::copy(file.path(), &file.temporary_path()).unwrap();
        let elsewhere = SlotStore::new(scratch.0.join("elsewhere"), TAG, 1);
        for day in 1..=9 {
            assert!(save_day(&elsewhere, "auto", day, None));
        }
        fs::copy(elsewhere.file("auto").unwrap().path(), file.path()).unwrap();
        let (loaded, source) = store.load("auto").unwrap();
        assert_eq!((day_of(&loaded), source), (9, Source::Primary));
        assert_eq!(store.list().unwrap()[0].metadata, b"day 9");
        // The next save keeps day 9 as its backup; day 1 is gone.
        assert!(save_day(&store, "auto", 2, None));
        assert_eq!(day_of(&store.load("auto").unwrap().0), 2);
        assert_eq!(backup_day(&store, "auto", 1), Some(9));
        assert!(!fs::is_file(&file.temporary_path()));

        // A real interrupted save (its temporary written to replace day
        // 2), then the player restores an older day-1 file by hand: its
        // sequence is lower than the temporary's, and it still wins, at
        // every step at which the next save may crash.
        for crash in 0..8 {
            let store = SlotStore::new(scratch.0.join(format!("restore-{crash}")), TAG, 1);
            let file = store.file("auto").unwrap();
            assert!(save_day(&store, "auto", 1, None));
            let day_one = fs::read(file.path()).unwrap();
            assert!(save_day(&store, "auto", 2, None));
            assert!(
                !save_day(&store, "auto", 3, Some(1)),
                "died after the temporary"
            );
            assert_eq!(day_of(&store.load("auto").unwrap().0), 3);
            fs::write(file.path(), &day_one).unwrap();
            let (restored, source) = store.load("auto").unwrap();
            assert_eq!((day_of(&restored), source), (1, Source::Primary));
            assert_eq!(store.list().unwrap()[0].metadata, b"day 1");
            let done = save_day(&store, "auto", 4, Some(crash));
            let now = day_of(&store.load("auto").unwrap().0);
            assert!(now == 1 || now == 4, "crash at {crash}: day {now}");
            assert_eq!(store.list().unwrap()[0].metadata, day_meta(now).as_bytes());
            if done {
                assert_eq!((now, backup_day(&store, "auto", 1)), (4, Some(1)));
            }
            assert!(save_day(&store, "auto", 5, None));
            assert_eq!(backup_day(&store, "auto", 1), Some(now), "crash at {crash}");
        }
    }

    #[test]
    fn a_slot_save_that_crashes_at_any_step_keeps_the_old_save_or_the_new() {
        let scratch = Scratch::new("slot-crash");
        let mut finished = false;
        for crash in 0..10 {
            let store = SlotStore::new(scratch.0.join(format!("at-{crash}")), TAG, 2);
            for day in 1..=2 {
                assert!(save_day(&store, "auto", day, None));
            }
            let done = save_day(&store, "auto", 3, Some(crash));
            finished |= done;
            let (file, source) = store.load("auto").unwrap();
            let now = day_of(&file);
            assert!(now == 2 || now == 3, "crash at {crash}: day {now}");
            assert_eq!(
                now == 3,
                done || source == Source::Temporary,
                "crash at {crash}"
            );
            let listed = store.list().unwrap();
            assert_eq!(
                (listed[0].metadata.as_slice(), listed[0].source),
                (day_meta(now).as_bytes(), source)
            );
            // A guarded save sees the interrupted one, and the next save
            // keeps whichever was current as its first backup.
            assert!(save_day(&store, "auto", 4, None));
            assert_eq!(day_of(&store.load("auto").unwrap().0), 4);
            assert_eq!(backup_day(&store, "auto", 1), Some(now), "crash at {crash}");
        }
        assert!(finished, "the last budget lets the save finish");
    }

    #[test]
    fn hostile_counts_are_bounded() {
        let scratch = Scratch::new("slot-counts");
        // A backup count or a rolling set of four billion would make
        // every load, save and pick walk four billion names.
        let store = SlotStore::new(&scratch.0, TAG, u32::MAX);
        store
            .save("auto", &SlotMeta::default(), save_with(1))
            .unwrap();
        store
            .save("auto", &SlotMeta::default(), save_with(2))
            .unwrap();
        assert_eq!(store.load("auto").unwrap().1, Source::Primary);
        assert!(fs::is_file(&store.file("auto").unwrap().backup_path(1)));
        assert_eq!(store.rolling_slot("roll", u32::MAX).unwrap(), "roll-1");
        assert_eq!(store.rolling_slot("roll", 0).unwrap(), "roll-1");
        // Limits of zero refuse every save rather than misbehave.
        let none = SlotStore::new(scratch.0.join("none"), TAG, 1).with_limits(Limits {
            max_sections: 0,
            max_section_bytes: 0,
            max_total_bytes: 0,
        });
        assert!(matches!(
            none.save("auto", &SlotMeta::default(), save_with(1)),
            Err(SaveError::LimitExceeded { .. })
        ));
        let huge = Limits {
            max_sections: usize::MAX,
            max_section_bytes: usize::MAX,
            max_total_bytes: usize::MAX,
        };
        assert_eq!(huge.max_file_bytes(), usize::MAX);
    }

    #[test]
    fn deleting_a_slot_removes_backups_a_larger_count_left_behind() {
        let scratch = Scratch::new("slot-delete");
        let wide = SlotStore::new(&scratch.0, TAG, 3);
        for day in 1..=4 {
            wide.save("keep", &SlotMeta::default(), save_with(day))
                .unwrap();
            wide.save("gone", &SlotMeta::default(), save_with(day))
                .unwrap();
        }
        let narrow = SlotStore::new(&scratch.0, TAG, 1);
        assert!(narrow.delete("gone").unwrap());
        assert!(!narrow.exists("gone"));
        let names: Vec<String> = narrow.list().unwrap().into_iter().map(|i| i.slot).collect();
        assert_eq!(names, ["keep"]);
        let left: Vec<String> = fs::read_dir(&scratch.0)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .filter(|name| name.starts_with("gone"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_save_that_brings_its_own_generation_stamp_is_refused() {
        let scratch = Scratch::new("slot-stamp");
        let store = SlotStore::new(&scratch.0, TAG, 1);
        let mut builder = save_with(1);
        builder
            .section(GENERATION_SECTION, 1, &[0], Compression::None)
            .unwrap();
        let error = store
            .save("auto", &SlotMeta::default(), builder)
            .unwrap_err();
        assert_eq!(error.to_string(), "section \"slot.gen\" appears twice");
        assert!(!store.file("auto").unwrap().exists());
    }

    #[test]
    fn deleting_from_a_directory_that_does_not_exist_finds_nothing() {
        let scratch = Scratch::new("slot-nodir");
        let store = SlotStore::new(scratch.0.join("never-made"), TAG, 1);
        assert!(!store.delete("auto").unwrap());
    }

    #[test]
    fn listing_a_directory_that_is_a_file_is_an_error() {
        let scratch = Scratch::new("slot-file-dir");
        let not_a_dir = scratch.0.join("plain");
        fs::write(&not_a_dir, b"x").unwrap();
        let store = SlotStore::new(&not_a_dir, TAG, 1);
        assert!(matches!(store.list(), Err(SaveError::Fs(_))));
    }

    #[test]
    fn slots_saved_by_another_application_or_over_the_limit_list_as_corrupt() {
        let scratch = Scratch::new("slot-foreign");
        let store = SlotStore::new(&scratch.0, TAG, 1);
        store
            .save("auto", &SlotMeta::default(), save_with(1))
            .unwrap();
        let other = SlotStore::new(&scratch.0, *b"OTHR", 1);
        let listed = other.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].health, SlotHealth::Corrupt);
        assert_eq!(listed[0].len, 0);

        let tight = SlotStore::new(&scratch.0, TAG, 1).with_limits(Limits {
            max_sections: 1,
            max_section_bytes: 1,
            max_total_bytes: 1,
        });
        let listed = tight.list().unwrap();
        assert_eq!(listed[0].health, SlotHealth::Corrupt);
        assert_eq!(store.list().unwrap()[0].health, SlotHealth::Ok);
    }

    #[test]
    fn slots_modified_at_the_same_instant_list_by_name() {
        let scratch = Scratch::new("slot-ties");
        let store = SlotStore::new(&scratch.0, TAG, 1);
        for name in ["beta", "alpha", "later"] {
            store
                .save(name, &SlotMeta::default(), save_with(1))
                .unwrap();
        }
        let same = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for name in ["beta", "alpha"] {
            let path = store.file(name).unwrap().path().to_owned();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(same).unwrap();
        }
        let names: Vec<String> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|info| info.slot)
            .collect();
        assert_eq!(names, ["later", "alpha", "beta"]);
    }
}
