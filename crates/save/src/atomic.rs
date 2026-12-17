//! Files that are never half written, with rotating backups.
//!
//! A write goes to `<name>.tmp` beside the target and is forced to the
//! device. Only then are the existing copies rotated (`<name>` becomes
//! `<name>.bak1`, `.bak1` becomes `.bak2`, …) and the temporary file
//! renamed into place. A write is *committed* by that last rename. A
//! crash at any instant leaves at least one whole copy on disk:
//!
//! | crash during            | on disk afterwards                         |
//! |-------------------------|--------------------------------------------|
//! | writing the temporary   | old primary intact, a partial `.tmp`       |
//! | rotating                | complete `.tmp`, old primary now `.bak1`   |
//! | the final rename        | either of the two states around it         |
//!
//! Which copy is current is decided by what the copies' content says,
//! never by which file names exist: see [`AtomicFile`].
//!
//! One writer per file at a time: the temporary has a fixed name, so two
//! writes of one path in flight at once (an autosave thread and a manual
//! save) interleave in it. Serialise the saves of one file.

use crate::error::SaveError;
use renew_platform::fs::{self, FsError};
use std::path::{Path, PathBuf};

/// Which copy of a file a load came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The file itself: nothing went wrong.
    Primary,
    /// A complete temporary file left by a write that was interrupted
    /// before it could be renamed into place, and shown by its content
    /// to be newer than the primary (see the [`AtomicFile`] rules).
    Temporary,
    /// Backup number `n` (1 is the most recent).
    Backup(u32),
}

impl Source {
    /// Position in the order copies are examined: temporary, primary,
    /// then the backups newest first.
    fn rank(self) -> u64 {
        match self {
            Self::Temporary => 0,
            Self::Primary => 1,
            Self::Backup(generation) => 1 + u64::from(generation),
        }
    }
}

/// What a copy's own content says about when it was written, for
/// choosing between copies by content rather than by file name.
///
/// Every field may be 0 for "not recorded"; [`Stamp::default`] is the
/// stamp of a format that records nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stamp {
    /// The format version the copy was written at; a higher version is
    /// more recent.
    pub version: u32,
    /// The write count: each write carries one more than the highest
    /// sequence of the copies it found ([`Prepared::next_sequence`]).
    pub sequence: u64,
    /// A fingerprint of this copy's content, such as a hash of its
    /// bytes.
    pub fingerprint: u64,
    /// The fingerprint of the copy this one was written to replace
    /// ([`Prepared::parent`]).
    pub parent: u64,
}

impl Stamp {
    /// Whether this copy was written to replace exactly `previous`: it
    /// names `previous`'s fingerprint as its parent and comes later in
    /// sequence. A copy edited, restored or downloaded after this one
    /// was written has another fingerprint, so a stale temporary never
    /// succeeds it.
    #[must_use]
    pub const fn succeeds(&self, previous: &Self) -> bool {
        self.parent != 0 && self.parent == previous.fingerprint && self.sequence > previous.sequence
    }

    /// The order of recency between copies with no lineage between them.
    const fn recency(&self) -> (u32, u64) {
        (self.version, self.sequence)
    }
}

/// Which of the copies that exist is the current one, by the rules in
/// the [`AtomicFile`] documentation. `copies` lists every existing copy
/// that was examined, in the order temporary, primary, backups newest
/// first, with `None` for a copy that was refused.
pub(crate) fn choose(copies: &[(Source, Option<Stamp>)]) -> Option<usize> {
    let valid = |wanted: Source| {
        copies
            .iter()
            .enumerate()
            .find_map(|(index, &(source, stamp))| {
                (source == wanted).then_some(stamp.map(|stamp| (index, stamp)))
            })
            .flatten()
    };
    let temporary = valid(Source::Temporary);
    if let Some((primary_index, primary)) = valid(Source::Primary) {
        return Some(match temporary {
            Some((index, stamp)) if stamp.succeeds(&primary) => index,
            _ => primary_index,
        });
    }
    if let (Some((index, stamp)), Some((_, backup))) = (temporary, valid(Source::Backup(1)))
        && stamp.succeeds(&backup)
    {
        return Some(index);
    }
    let mut best: Option<(usize, Stamp)> = None;
    for (index, &(_, stamp)) in copies.iter().enumerate() {
        if let Some(stamp) = stamp
            && best.is_none_or(|(_, held)| stamp.recency() > held.recency())
        {
            best = Some((index, stamp));
        }
    }
    best.map(|(index, _)| index)
}

/// A copy that a load examined and refused, and why.
#[derive(Debug)]
pub struct Refusal {
    /// Which copy.
    pub source: Source,
    /// Why it was refused (a read error, or the parser's error).
    pub error: SaveError,
}

/// What [`AtomicFile::load_parsed`] and [`AtomicFile::load_stamped`]
/// found.
#[derive(Debug)]
pub struct Parsed<T> {
    /// What the parser made of the accepted copy.
    pub value: T,
    /// Which copy that was.
    pub source: Source,
    /// The accepted copy's size, in bytes.
    pub len: u64,
    /// Every copy that exists, was refused, and would otherwise have
    /// come before the accepted one: a temporary, the primary (always,
    /// when it was refused) and the backups newer than the accepted one,
    /// in that order. Empty when nothing was refused; a refused primary
    /// is the reason recent progress may be missing, for the player or
    /// for a log.
    pub refused: Vec<Refusal>,
}

/// What [`AtomicFile::load`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    /// The bytes of the copy that was accepted.
    pub bytes: Vec<u8>,
    /// Which copy that was.
    pub source: Source,
    /// How many copies that would otherwise have come before it existed
    /// and were refused (as [`Parsed::refused`] lists them).
    pub rejected: u32,
}

/// What [`AtomicFile::prepare`] found: what a write about to happen
/// replaces, and how the new copy should stamp itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The current copy — the one a load returns, which the write
    /// replaces — and its stamp; `None` when no valid copy exists.
    pub current: Option<(Source, Stamp)>,
    /// The sequence the new copy should carry: one more than the highest
    /// sequence of every valid copy examined (the temporary, the primary,
    /// and the backups when the primary is not valid).
    pub next_sequence: u64,
    /// The current copy is the temporary: promote it first.
    promote: bool,
    /// The primary is valid (rotated into the backups by a promotion).
    primary_valid: bool,
}

impl Prepared {
    /// The fingerprint the new copy should name as its parent: the
    /// current copy's, or 0 when there is none.
    #[must_use]
    pub const fn parent(&self) -> u64 {
        match self.current {
            Some((_, stamp)) => stamp.fingerprint,
            None => 0,
        }
    }

    /// The current copy's version, if there is a current copy.
    #[must_use]
    pub const fn current_version(&self) -> Option<u32> {
        match self.current {
            Some((_, stamp)) => Some(stamp.version),
            None => None,
        }
    }

    /// Whether the write keeps the copy it replaces as the first backup:
    /// it does when that copy is valid.
    const fn rotates(&self) -> bool {
        self.promote || self.primary_valid
    }
}

/// The most backup generations a file keeps: every load and write
/// looks at each one, so the count is bounded.
pub const MAX_BACKUPS: u32 = 64;

/// How many file-system steps a write may still take. Production code
/// never limits it; tests stop a write part-way to stand for a crash at
/// that step.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget(Option<usize>);

impl Budget {
    /// No limit: the write runs to the end.
    pub(crate) const fn unlimited() -> Self {
        Self(None)
    }

    /// Stop after `steps` steps.
    #[cfg(test)]
    pub(crate) const fn steps(steps: usize) -> Self {
        Self(Some(steps))
    }

    /// Whether the next step is the one the write stops at.
    const fn exhausted(&self) -> bool {
        matches!(self.0, Some(0))
    }

    /// Take one step on `path`, or stop.
    fn step(&mut self, path: &Path) -> Result<(), SaveError> {
        match &mut self.0 {
            None => Ok(()),
            Some(0) => Err(SaveError::Fs(FsError::Io {
                path: path.to_path_buf(),
                kind: std::io::ErrorKind::Interrupted,
            })),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
        }
    }
}

/// What a look at every copy found (see [`AtomicFile::survey`]).
struct Survey<T> {
    /// Every existing copy examined, in examination order.
    seen: Vec<(Source, Option<Stamp>)>,
    refusals: Vec<Refusal>,
    temporary: Option<(T, u64)>,
    primary: Option<(T, u64)>,
    /// The most recent valid backup (examined only without a valid
    /// primary); earlier backups win ties.
    backup: Option<(Source, Stamp, T, u64)>,
}

impl<T> Survey<T> {
    fn primary_valid(&self) -> bool {
        self.primary.is_some()
    }

    /// The value and length of the copy `source`, if it was kept.
    fn take(&mut self, source: Source) -> Option<(T, u64)> {
        match source {
            Source::Temporary => self.temporary.take(),
            Source::Primary => self.primary.take(),
            Source::Backup(_) => self
                .backup
                .take()
                .filter(|(kept, ..)| *kept == source)
                .map(|(_, _, value, len)| (value, len)),
        }
    }
}

/// A file written atomically, with up to `backups` older generations
/// kept beside it.
///
/// # Which copy is current
///
/// Copies are chosen by what their **content** says, never by which file
/// names happen to exist: other programs write these files too. A cloud
/// client downloads a newer primary, a player restores an old save, a
/// settings file is edited by hand — and a complete `.tmp` left by a
/// crash (or by a rename another process refused) may be sitting beside
/// it, older than all of them.
///
/// A format that can say when a copy was written gives each copy a
/// [`Stamp`]: its version, a write sequence number, its own fingerprint
/// and the fingerprint of the copy it was written to replace. The
/// current copy is then, in order:
///
/// 1. a valid temporary that [succeeds](Stamp::succeeds) a valid
///    primary — a write interrupted before its final rename, written to
///    replace exactly the primary that is there;
/// 2. otherwise a valid primary — a committed copy is never overridden
///    by a temporary that cannot show it was written to replace it;
/// 3. with no valid primary, a valid temporary that succeeds the first
///    backup — a write interrupted between rotating the primary away and
///    renaming the temporary into place;
/// 4. otherwise the most recent valid copy by (version, sequence), the
///    temporary first among equals and then the backups, newest first.
///
/// A format that records nothing ([`AtomicFile::load`],
/// [`AtomicFile::load_parsed`], [`AtomicFile::write_keeping_valid`])
/// gives every valid copy the same empty stamp, so rules 1 and 3 never
/// apply: a valid primary is current, and a temporary is used only when
/// the primary is missing or damaged.
///
/// Before a write replaces anything, a temporary that is the current
/// copy is promoted to the primary name ([`AtomicFile::prepare`] and
/// [`AtomicFile::write_prepared`], or [`AtomicFile::recover`]), so the
/// write cannot truncate the newest copy. A temporary that is not
/// current — a write that never committed, overtaken by a change made
/// to the file after it — is replaced by the next write; a committed
/// copy is only ever rotated into the backups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtomicFile {
    path: PathBuf,
    backups: u32,
}

impl AtomicFile {
    /// The file at `path`, keeping `backups` older generations
    /// (`path.bak1` … `path.bakN`; zero keeps none). A count over
    /// [`MAX_BACKUPS`] is taken as [`MAX_BACKUPS`].
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, backups: u32) -> Self {
        Self {
            path: path.into(),
            backups: backups.min(MAX_BACKUPS),
        }
    }

    /// The primary path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The path of the temporary file a write goes through.
    #[must_use]
    pub fn temporary_path(&self) -> PathBuf {
        fs::sibling_with_suffix(&self.path, ".tmp")
    }

    /// The path of backup `generation` (1 is the most recent).
    #[must_use]
    pub fn backup_path(&self, generation: u32) -> PathBuf {
        fs::sibling_with_suffix(&self.path, &format!(".bak{generation}"))
    }

    fn parent(&self) -> Option<&Path> {
        self.path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
    }

    /// Replace the file with `bytes`, rotating the copy it replaces into
    /// the backups.
    ///
    /// The bytes are opaque here, so nothing can tell a complete
    /// temporary left by an interrupted write from a torn one: such a
    /// temporary is **not** recovered, it is replaced, and the primary is
    /// rotated whatever its state. When the content can be checked, use
    /// [`write_keeping_valid`](Self::write_keeping_valid) (or
    /// [`prepare`](Self::prepare) and
    /// [`write_prepared`](Self::write_prepared)), which recover such a
    /// temporary first and never rotate a damaged primary in.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`]. If the temporary file cannot be written the
    /// existing copies are untouched.
    pub fn write(&self, bytes: &[u8]) -> Result<(), SaveError> {
        self.write_rotating(bytes, true, &mut Budget::unlimited())
    }

    /// Replace the file with `bytes`, rotating the copy it replaces into
    /// the backups **only if `valid` accepts it**.
    ///
    /// A temporary left by an interrupted write is promoted first when
    /// it is the current copy — for content with no [`Stamp`] that is
    /// when the primary is missing or damaged and the temporary is valid
    /// — so the write cannot truncate it. A primary that is already
    /// damaged is worth nothing as a backup, and rotating it in would
    /// push a good generation out: it is simply overwritten and the
    /// backups stay as they are.
    ///
    /// # Errors
    ///
    /// As [`write`](Self::write).
    pub fn write_keeping_valid(
        &self,
        bytes: &[u8],
        limit: usize,
        mut valid: impl FnMut(&[u8]) -> bool,
    ) -> Result<(), SaveError> {
        let prepared = self.prepare(limit, |bytes| valid(bytes).then(Stamp::default));
        self.write_prepared(bytes, &prepared)
    }

    /// Look at every copy, as a write about to happen must: which copy
    /// is current (the one the new copy replaces, and whose fingerprint
    /// it names as its parent) and which sequence the new copy carries.
    /// Nothing on disk changes.
    ///
    /// `judge` answers a copy's [`Stamp`], or `None` for a copy that is
    /// not valid. Each copy is read with a bound of `limit` bytes.
    ///
    /// Pass the answer to [`write_prepared`](Self::write_prepared), with
    /// nothing else writing the file in between.
    pub fn prepare(&self, limit: usize, mut judge: impl FnMut(&[u8]) -> Option<Stamp>) -> Prepared {
        let survey = self.survey(limit, &mut |bytes: Vec<u8>| {
            judge(&bytes)
                .map(|stamp| ((), stamp))
                .ok_or(SaveError::NoValidCopy {
                    path: PathBuf::new(),
                    rejected: 1,
                })
        });
        let current = choose(&survey.seen)
            .and_then(|index| survey.seen.get(index))
            .and_then(|&(source, stamp)| stamp.map(|stamp| (source, stamp)));
        let next_sequence = survey
            .seen
            .iter()
            .filter_map(|(_, stamp)| stamp.map(|stamp| stamp.sequence))
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        Prepared {
            current,
            next_sequence,
            promote: matches!(current, Some((Source::Temporary, _))),
            primary_valid: survey.primary_valid(),
        }
    }

    /// Write `bytes` as [`prepare`](Self::prepare) planned: first
    /// promote a temporary that is the current copy (rotating a valid
    /// primary into the backups), then write the new copy, keeping the
    /// copy it replaces as the first backup when that copy is valid.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`]. Every copy is on disk under one of its names
    /// whatever step fails; a complete temporary left behind by a failed
    /// rename is the newest copy, and is found as such by the next load
    /// or write when its stamp shows it was written to replace the
    /// primary.
    pub fn write_prepared(&self, bytes: &[u8], prepared: &Prepared) -> Result<(), SaveError> {
        self.write_prepared_until(bytes, prepared, &mut Budget::unlimited())
    }

    pub(crate) fn write_prepared_until(
        &self,
        bytes: &[u8],
        prepared: &Prepared,
        budget: &mut Budget,
    ) -> Result<(), SaveError> {
        if prepared.promote {
            self.commit_temporary(prepared.primary_valid, budget)?;
        }
        self.write_rotating(bytes, prepared.rotates(), budget)
    }

    /// The write itself; `rotate` says whether the copy being replaced
    /// is worth keeping as the first backup.
    fn write_rotating(
        &self,
        bytes: &[u8],
        rotate: bool,
        budget: &mut Budget,
    ) -> Result<(), SaveError> {
        if let Some(parent) = self.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = self.temporary_path();
        if budget.exhausted() {
            // Stopped while the temporary was being written: half of it.
            fs::write_new_synced(&temporary, bytes.get(..bytes.len() / 2).unwrap_or(&[]))?;
        }
        budget.step(&temporary)?;
        fs::write_new_synced(&temporary, bytes)?;
        self.commit_temporary(rotate, budget)
    }

    /// Move the (complete, synced) temporary into place, first rotating
    /// the primary into the backups if `rotate` says it is worth keeping.
    fn commit_temporary(&self, rotate: bool, budget: &mut Budget) -> Result<(), SaveError> {
        let temporary = self.temporary_path();
        if rotate && self.backups > 0 && fs::is_file(&self.path) {
            // Oldest first, so each rename lands on a free name (or on
            // the generation that is being dropped).
            for generation in (1..self.backups).rev() {
                let from = self.backup_path(generation);
                if fs::is_file(&from) {
                    budget.step(&from)?;
                    fs::rename(&from, &self.backup_path(generation + 1))?;
                }
            }
            budget.step(&self.path)?;
            fs::rename(&self.path, &self.backup_path(1))?;
        }
        budget.step(&temporary)?;
        fs::rename(&temporary, &self.path)?;
        if let Some(parent) = self.parent() {
            fs::sync_dir(parent)?;
        }
        Ok(())
    }

    /// Promote a temporary file left by an interrupted write to the
    /// primary name when it is the current copy, rotating the primary
    /// into the backups if `valid` accepts it. Answers whether there was
    /// one to promote.
    ///
    /// The content has no [`Stamp`] here, so a temporary is current only
    /// when `valid` accepts it and refuses the primary (or the primary is
    /// missing): a valid primary is a committed copy, and a leftover
    /// temporary cannot show it was written to replace it. Such a
    /// temporary is left for the next write to replace.
    /// [`write_keeping_valid`](Self::write_keeping_valid) does this
    /// before writing.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`] if the promotion cannot be completed; every copy
    /// is still on disk under one of its names.
    pub fn recover(
        &self,
        limit: usize,
        mut valid: impl FnMut(&[u8]) -> bool,
    ) -> Result<bool, SaveError> {
        let prepared = self.prepare(limit, |bytes| valid(bytes).then(Stamp::default));
        if prepared.promote {
            self.commit_temporary(prepared.primary_valid, &mut Budget::unlimited())?;
        }
        Ok(prepared.promote)
    }

    /// Every copy that may exist, in examination order: temporary,
    /// primary, backups newest first.
    pub(crate) fn candidates(&self) -> impl Iterator<Item = (Source, PathBuf)> + '_ {
        [
            (Source::Temporary, self.temporary_path()),
            (Source::Primary, self.path.clone()),
        ]
        .into_iter()
        .chain(
            (1..=self.backups)
                .map(|generation| (Source::Backup(generation), self.backup_path(generation))),
        )
    }

    /// Read and judge one copy; `None` if it does not exist.
    fn examine<T>(
        path: &Path,
        limit: usize,
        judge: &mut impl FnMut(Vec<u8>) -> Result<(T, Stamp), SaveError>,
    ) -> Option<Result<(T, Stamp, u64), SaveError>> {
        match fs::read_bounded(path, limit) {
            Err(FsError::NotFound { .. }) => None,
            Err(error) => Some(Err(error.into())),
            Ok(bytes) => {
                let len = bytes.len() as u64;
                Some(judge(bytes).map(|(value, stamp)| (value, stamp, len)))
            }
        }
    }

    /// Judge the temporary and the primary, and — when the primary is
    /// not valid — every backup, keeping only the values that can still
    /// be chosen.
    fn survey<T>(
        &self,
        limit: usize,
        judge: &mut impl FnMut(Vec<u8>) -> Result<(T, Stamp), SaveError>,
    ) -> Survey<T> {
        let mut survey = Survey {
            seen: Vec::new(),
            refusals: Vec::new(),
            temporary: None,
            primary: None,
            backup: None,
        };
        for (source, path) in self.candidates() {
            if matches!(source, Source::Backup(_)) && survey.primary_valid() {
                // A valid primary is current or is succeeded by the
                // temporary; no backup can be chosen.
                break;
            }
            match Self::examine(&path, limit, judge) {
                None => {}
                Some(Err(error)) => {
                    survey.seen.push((source, None));
                    survey.refusals.push(Refusal { source, error });
                }
                Some(Ok((value, stamp, len))) => {
                    survey.seen.push((source, Some(stamp)));
                    match source {
                        Source::Temporary => survey.temporary = Some((value, len)),
                        Source::Primary => survey.primary = Some((value, len)),
                        Source::Backup(_) => {
                            let better = survey
                                .backup
                                .as_ref()
                                .is_none_or(|(_, held, _, _)| stamp.recency() > held.recency());
                            if better {
                                survey.backup = Some((source, stamp, value, len));
                            }
                        }
                    }
                }
            }
        }
        survey
    }

    /// The current copy as `judge` sees it, by the rules in the
    /// [`AtomicFile`] documentation.
    fn select<T>(
        &self,
        limit: usize,
        mut judge: impl FnMut(Vec<u8>) -> Result<(T, Stamp), SaveError>,
    ) -> Result<Parsed<T>, SaveError> {
        let mut survey = self.survey(limit, &mut judge);
        let chosen = choose(&survey.seen)
            .and_then(|index| survey.seen.get(index))
            .map(|&(source, _)| source);
        let found = chosen.and_then(|source| Some((source, survey.take(source)?)));
        let Some((source, (value, len))) = found else {
            return Err(if survey.seen.is_empty() {
                SaveError::Missing {
                    path: self.path.clone(),
                }
            } else {
                SaveError::NoValidCopy {
                    path: self.path.clone(),
                    rejected: u32::try_from(survey.refusals.len()).unwrap_or(u32::MAX),
                }
            });
        };
        let refused = survey
            .refusals
            .into_iter()
            .filter(|refusal| {
                refusal.source == Source::Primary || refusal.source.rank() < source.rank()
            })
            .collect();
        Ok(Parsed {
            value,
            source,
            len,
            refused,
        })
    }

    /// Load the current copy of content `valid` accepts and that records
    /// no [`Stamp`]: a valid primary; otherwise the first valid copy of
    /// the temporary and the backups, newest first.
    ///
    /// Each copy is read with a bound of `limit` bytes, so a damaged
    /// directory entry cannot make the load allocate without end. A copy
    /// that is missing is skipped; one that cannot be read, is over the
    /// limit, or is refused by `valid` counts as rejected.
    ///
    /// # Errors
    ///
    /// [`SaveError::Missing`] if no copy exists at all, and
    /// [`SaveError::NoValidCopy`] if every copy that exists was refused.
    pub fn load(
        &self,
        limit: usize,
        mut valid: impl FnMut(&[u8]) -> bool,
    ) -> Result<Loaded, SaveError> {
        let parsed = self.select(limit, |bytes| {
            if valid(&bytes) {
                Ok((bytes, Stamp::default()))
            } else {
                Err(SaveError::NoValidCopy {
                    path: PathBuf::new(),
                    rejected: 1,
                })
            }
        })?;
        Ok(Loaded {
            bytes: parsed.value,
            source: parsed.source,
            rejected: u32::try_from(parsed.refused.len()).unwrap_or(u32::MAX),
        })
    }

    /// [`load`](Self::load) with a parser, keeping what it made of the
    /// copy that is used — one read and one parse of it, instead of a
    /// validation pass and a second parse — and saying why each copy
    /// examined before it was refused.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load).
    pub fn load_parsed<T>(
        &self,
        limit: usize,
        mut parse: impl FnMut(&[u8]) -> Result<T, SaveError>,
    ) -> Result<Parsed<T>, SaveError> {
        self.select(limit, |bytes| {
            parse(&bytes).map(|value| (value, Stamp::default()))
        })
    }

    /// Load the current copy of content that records a [`Stamp`]:
    /// `parse` answers what it made of a copy and that copy's stamp, and
    /// the copy is chosen by the rules in the [`AtomicFile`]
    /// documentation. Copies are read with a bound of `limit` bytes; the
    /// backups are read only when the primary is not valid.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load).
    pub fn load_stamped<T>(
        &self,
        limit: usize,
        mut parse: impl FnMut(&[u8]) -> Result<(T, Stamp), SaveError>,
    ) -> Result<Parsed<T>, SaveError> {
        self.select(limit, |bytes| parse(&bytes))
    }

    /// Whether the primary or any other copy exists.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.candidates().any(|(_, path)| fs::is_file(&path))
    }

    /// Delete the file, its temporary and every backup. Answers whether
    /// anything was there.
    ///
    /// # Errors
    ///
    /// [`SaveError::Fs`] for the first copy that exists and cannot be
    /// deleted.
    pub fn remove_all(&self) -> Result<bool, SaveError> {
        let mut any = false;
        for (_, path) in self.candidates() {
            any |= fs::remove_file_if_exists(&path)?;
        }
        Ok(any)
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use renew_platform::fs;
    use std::path::PathBuf;

    /// A fresh directory for one test, removed when the test ends.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("renew-save-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("the scratch directory can be created");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Scratch;
    use super::*;
    use crate::hash::hash64;

    /// Content is valid when it starts with `ok`.
    fn valid(bytes: &[u8]) -> bool {
        bytes.starts_with(b"ok")
    }

    #[test]
    fn writes_rotate_backups_and_loads_take_the_newest_valid_copy() {
        let scratch = Scratch::new("atomic");
        let file = AtomicFile::new(scratch.0.join("nested/dir/save.dat"), 2);
        assert!(!file.exists());
        assert!(matches!(
            file.load(1024, valid),
            Err(SaveError::Missing { .. })
        ));

        file.write(b"ok 1").unwrap();
        file.write(b"ok 2").unwrap();
        file.write(b"ok 3").unwrap();
        file.write(b"ok 4").unwrap();
        assert!(!fs::is_file(&file.temporary_path()));
        assert_eq!(fs::read(&file.backup_path(1)).unwrap(), b"ok 3");
        assert_eq!(fs::read(&file.backup_path(2)).unwrap(), b"ok 2");
        assert!(
            !fs::is_file(&file.backup_path(3)),
            "only two generations are kept"
        );
        let loaded = file.load(1024, valid).unwrap();
        assert_eq!(
            (loaded.bytes.as_slice(), loaded.source, loaded.rejected),
            (&b"ok 4"[..], Source::Primary, 0)
        );

        // The primary is damaged: the newest backup is used.
        fs::write(file.path(), b"garbage").unwrap();
        let loaded = file.load(1024, valid).unwrap();
        assert_eq!(
            (loaded.bytes.as_slice(), loaded.source, loaded.rejected),
            (&b"ok 3"[..], Source::Backup(1), 1)
        );

        // Both damaged: the older backup.
        fs::write(&file.backup_path(1), b"").unwrap();
        let loaded = file.load(1024, valid).unwrap();
        assert_eq!((loaded.source, loaded.rejected), (Source::Backup(2), 2));

        // With no valid primary, a whole temporary left by a write that
        // was interrupted after rotating comes before the backups; the
        // refused primary is still reported.
        fs::write(&file.temporary_path(), b"ok 5").unwrap();
        let loaded = file.load(1024, valid).unwrap();
        assert_eq!(
            (loaded.bytes.as_slice(), loaded.source, loaded.rejected),
            (&b"ok 5"[..], Source::Temporary, 1)
        );
        // A write interrupted *while* writing the temporary: skipped.
        fs::write(&file.temporary_path(), b"o").unwrap();
        assert_eq!(file.load(1024, valid).unwrap().source, Source::Backup(2));

        // Over the size bound counts as refused, like any other damage.
        assert!(matches!(
            file.load(1, valid),
            Err(SaveError::NoValidCopy { rejected: 4, .. })
        ));
        let parsed = file
            .load_parsed(1024, |bytes| {
                if valid(bytes) {
                    Ok(bytes.len())
                } else {
                    Err(SaveError::BadMagic)
                }
            })
            .unwrap();
        assert_eq!((parsed.source, parsed.value), (Source::Backup(2), 4));
        let refused: Vec<Source> = parsed.refused.iter().map(|r| r.source).collect();
        assert_eq!(
            refused,
            [Source::Temporary, Source::Primary, Source::Backup(1)]
        );
        fs::remove_file(&file.temporary_path()).unwrap();

        // Overwriting a damaged primary does not push a good backup out.
        file.write_keeping_valid(b"ok 6", 1024, valid).unwrap();
        assert_eq!(fs::read(&file.backup_path(2)).unwrap(), b"ok 2");
        assert_eq!(file.load(1024, valid).unwrap().source, Source::Primary);
        // A healthy primary is rotated as usual.
        file.write_keeping_valid(b"ok 7", 1024, valid).unwrap();
        assert_eq!(fs::read(&file.backup_path(1)).unwrap(), b"ok 6");

        assert!(file.remove_all().unwrap());
        assert!(!file.exists());
        assert!(!file.remove_all().unwrap());
    }

    #[test]
    fn a_leftover_temporary_never_outranks_a_valid_primary_it_cannot_show_it_replaces() {
        let scratch = Scratch::new("atomic-temporary");
        let file = AtomicFile::new(scratch.0.join("save.dat"), 2);
        file.write(b"ok 2").unwrap();
        // A complete temporary beside a valid primary: a write that never
        // committed, or one overtaken by a change made to the file after
        // it (a download, a restore, a hand edit). With nothing in the
        // content to say otherwise, the committed primary is current and
        // nothing is promoted.
        fs::write(&file.temporary_path(), b"ok stale").unwrap();
        let loaded = file.load(1024, valid).unwrap();
        assert_eq!(
            (loaded.bytes.as_slice(), loaded.source),
            (&b"ok 2"[..], Source::Primary)
        );
        assert!(!file.recover(1024, valid).unwrap());
        assert_eq!(fs::read(file.path()).unwrap(), b"ok 2");
        // The next write replaces the leftover and keeps the primary.
        file.write_keeping_valid(b"ok 3", 1024, valid).unwrap();
        assert_eq!(fs::read(file.path()).unwrap(), b"ok 3");
        assert_eq!(fs::read(&file.backup_path(1)).unwrap(), b"ok 2");
        assert!(!fs::is_file(&file.backup_path(2)));

        // Died between rotation and the final rename: no primary, so the
        // whole temporary is current and is promoted before a write.
        fs::write(&file.temporary_path(), b"ok 4").unwrap();
        fs::rename(file.path(), &file.backup_path(1)).unwrap();
        fs::write(&file.backup_path(2), b"ok 2").unwrap();
        assert!(file.recover(1024, valid).unwrap());
        assert_eq!(fs::read(file.path()).unwrap(), b"ok 4");
        assert_eq!(fs::read(&file.backup_path(1)).unwrap(), b"ok 3");
        assert!(!fs::is_file(&file.temporary_path()));
        assert!(
            !file.recover(1024, valid).unwrap(),
            "nothing left to promote"
        );
        // The same state reached by a plain write keeps the temporary's
        // save as the first backup (the reviewer's m1 state).
        fs::rename(file.path(), &file.temporary_path()).unwrap();
        file.write_keeping_valid(b"ok 5", 1024, valid).unwrap();
        assert_eq!(fs::read(file.path()).unwrap(), b"ok 5");
        assert_eq!(fs::read(&file.backup_path(1)).unwrap(), b"ok 4");
        // A torn temporary is not promoted.
        fs::write(&file.temporary_path(), b"o").unwrap();
        fs::remove_file(file.path()).unwrap();
        assert!(!file.recover(1024, valid).unwrap());
        assert_eq!(file.load(1024, valid).unwrap().source, Source::Backup(1));
    }

    #[cfg(windows)]
    #[test]
    fn a_held_primary_is_the_file_named_in_use_whatever_the_backups() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let scratch = Scratch::new("atomic-held");
        for backups in [0, 1, 2] {
            let file = AtomicFile::new(scratch.0.join(format!("held{backups}.dat")), backups);
            file.write(b"ok 1").unwrap();
            file.write(b"ok 2").unwrap();
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(file.path())
                .unwrap();
            let error = file.write(b"ok 3").unwrap_err();
            drop(held);
            assert!(
                matches!(&error, SaveError::Fs(FsError::InUse { path }) if path == file.path()),
                "backups {backups}: {error}"
            );
            // Nothing committed was lost, and the leftover temporary does
            // not outrank the primary it could not replace.
            let loaded = file.load(1024, valid).unwrap();
            assert_eq!(
                (loaded.bytes.as_slice(), loaded.source),
                (&b"ok 2"[..], Source::Primary)
            );
        }
    }

    // A format that stamps itself, for the crash tests: "ok", version,
    // sequence, parent, then the payload. The fingerprint is a hash of
    // the whole copy.
    fn stamped(version: u32, sequence: u64, parent: u64, payload: &str) -> Vec<u8> {
        let mut bytes = b"ok".to_vec();
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.extend_from_slice(&parent.to_le_bytes());
        bytes.extend_from_slice(payload.as_bytes());
        bytes
    }

    fn judge(bytes: &[u8]) -> Option<Stamp> {
        let body = bytes.strip_prefix(b"ok")?;
        let field = |at: usize, len: usize| body.get(at..at + len);
        Some(Stamp {
            version: u32::from_le_bytes(field(0, 4)?.try_into().ok()?),
            sequence: u64::from_le_bytes(field(4, 8)?.try_into().ok()?),
            parent: u64::from_le_bytes(field(12, 8)?.try_into().ok()?),
            fingerprint: hash64(bytes, 0),
        })
    }

    fn payload(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes.get(22..).unwrap_or(&[])).into_owned()
    }

    /// The payload a load returns now.
    fn current(file: &AtomicFile) -> Option<String> {
        file.load_stamped(1 << 20, |bytes| {
            judge(bytes)
                .map(|stamp| (payload(bytes), stamp))
                .ok_or(SaveError::BadMagic)
        })
        .ok()
        .map(|parsed| parsed.value)
    }

    /// Save `text` the way a store does, stopping after `budget` steps.
    fn save(file: &AtomicFile, text: &str, budget: Budget) -> Result<(), SaveError> {
        let prepared = file.prepare(1 << 20, judge);
        let bytes = stamped(1, prepared.next_sequence, prepared.parent(), text);
        file.write_prepared_until(&bytes, &prepared, &mut { budget })
    }

    /// Every valid payload on disk under any name.
    fn on_disk(file: &AtomicFile) -> Vec<String> {
        file.candidates()
            .filter_map(|(_, path)| fs::read(&path).ok())
            .filter(|bytes| judge(bytes).is_some())
            .map(|bytes| payload(&bytes))
            .collect()
    }

    /// Steps a full save takes from the state `setup` leaves.
    fn steps_of(scratch: &Scratch, backups: u32, setup: &dyn Fn(&AtomicFile)) -> usize {
        (0..64)
            .find(|&steps| {
                let file = fresh(scratch, backups, setup);
                save(&file, "probe", Budget::steps(steps)).is_ok()
            })
            .unwrap_or(64)
    }

    fn fresh(scratch: &Scratch, backups: u32, setup: &dyn Fn(&AtomicFile)) -> AtomicFile {
        let _ = fs::remove_dir_all(&scratch.0);
        fs::create_dir_all(&scratch.0).unwrap();
        let file = AtomicFile::new(scratch.0.join("save.dat"), backups);
        setup(&file);
        file
    }

    #[test]
    fn a_crash_at_every_step_of_a_save_loses_nothing_committed() {
        let scratch = Scratch::new("atomic-crash");
        // Committed history "a", "b", "c" (primary "c").
        let history = |file: &AtomicFile| {
            for text in ["a", "b", "c"] {
                save(file, text, Budget::unlimited()).unwrap();
            }
        };
        for backups in [0, 1, 2] {
            let total = steps_of(&scratch, backups, &history);
            assert!(total >= 2, "a save takes steps");
            for first in 0..=total {
                let file = fresh(&scratch, backups, &history);
                let crashed = save(&file, "d", Budget::steps(first)).is_err();
                assert_eq!(crashed, first < total);
                // Whatever the step, the load is the committed "c" or the
                // new "d", never anything older.
                let after_first = current(&file).unwrap();
                assert!(
                    after_first == "c" || after_first == "d",
                    "backups {backups}, crash at {first}: {after_first}"
                );
                if !crashed {
                    assert_eq!(after_first, "d");
                }
                // A second crash, at every step of the next save (which
                // first promotes an interrupted "d" when it is current):
                // the load is what it was, or the new "e".
                for second in 0..=steps_of(&scratch, backups, &|f: &AtomicFile| {
                    history(f);
                    let _ = save(f, "d", Budget::steps(first));
                }) {
                    let file = fresh(&scratch, backups, &|f: &AtomicFile| {
                        history(f);
                        let _ = save(f, "d", Budget::steps(first));
                    });
                    let crashed_again = save(&file, "e", Budget::steps(second)).is_err();
                    let now = current(&file).unwrap();
                    assert!(
                        now == after_first || now == "e",
                        "backups {backups}, crashes at {first} and {second}: {now} after {after_first}"
                    );
                    // A finished save keeps what it replaced as a backup.
                    if !crashed_again {
                        assert_eq!(now, "e");
                        if backups > 0 {
                            assert!(on_disk(&file).contains(&after_first));
                        }
                    }
                    // The last save always completes and takes over.
                    save(&file, "f", Budget::unlimited()).unwrap();
                    assert_eq!(current(&file).unwrap(), "f");
                    if backups > 0 {
                        assert!(on_disk(&file).contains(&now), "{now} was kept");
                    }
                }
            }
        }
    }

    #[test]
    fn a_stale_temporary_never_beats_a_primary_changed_after_it() {
        let scratch = Scratch::new("atomic-stale");
        // A save of "mine" died after its temporary was complete, before
        // anything was renamed: the temporary succeeds "base".
        let stale = |file: &AtomicFile| {
            save(file, "base", Budget::unlimited()).unwrap();
            assert!(save(file, "mine", Budget::steps(1)).is_err());
            assert_eq!(
                current(file).unwrap(),
                "mine",
                "an interrupted save is kept"
            );
        };
        // Then something else replaced the primary. Its sequence can be
        // higher (a download continuing the history), equal, or lower
        // (a restored older save, or another machine's shorter history):
        // none of them is the copy the temporary was written to replace.
        for (sequence, text) in [(9, "download"), (2, "same-age"), (1, "restored")] {
            for backups in [0, 1, 2] {
                let replaced = |file: &AtomicFile| {
                    stale(file);
                    fs::write(file.path(), &stamped(1, sequence, 77, text)).unwrap();
                };
                let file = fresh(&scratch, backups, &replaced);
                assert_eq!(
                    current(&file).unwrap(),
                    text,
                    "the newer primary is current"
                );
                let total = steps_of(&scratch, backups, &replaced);
                for crash in 0..=total {
                    let file = fresh(&scratch, backups, &replaced);
                    let crashed = save(&file, "next", Budget::steps(crash)).is_err();
                    let now = current(&file).unwrap();
                    assert!(
                        now == text || now == "next",
                        "{text}, backups {backups}, crash at {crash}: {now}"
                    );
                    assert_ne!(now, "mine", "the stale temporary never comes back");
                    if !crashed && backups > 0 {
                        assert!(on_disk(&file).contains(&text.to_owned()), "{text} was kept");
                    }
                    // The next full save never loses the newer copy.
                    save(&file, "last", Budget::unlimited()).unwrap();
                    assert_eq!(current(&file).unwrap(), "last");
                    if backups > 0 {
                        assert!(on_disk(&file).contains(&now), "{now} was kept");
                    }
                }
            }
        }
    }

    #[test]
    fn hostile_stamps_saturate_and_never_outrank_the_primary() {
        let scratch = Scratch::new("atomic-hostile");
        let file = AtomicFile::new(scratch.0.join("save.dat"), 1);
        // A primary claiming the last sequence there is, and a version
        // no build has.
        fs::write(file.path(), &stamped(u32::MAX, u64::MAX, u64::MAX, "max")).unwrap();
        let prepared = file.prepare(1 << 20, judge);
        assert_eq!(prepared.next_sequence, u64::MAX, "saturates");
        assert_eq!(prepared.current_version(), Some(u32::MAX));
        // A save interrupted after its temporary cannot show it is later
        // than the primary, so the committed primary stays current.
        assert!(save(&file, "next", Budget::steps(1)).is_err());
        assert_eq!(current(&file).unwrap(), "max");
        // A finished save takes over and keeps the primary as the backup.
        save(&file, "next", Budget::unlimited()).unwrap();
        assert_eq!(current(&file).unwrap(), "next");
        assert_eq!(on_disk(&file), ["next", "max"]);
        // A temporary naming itself as its own parent, or a parent of 0,
        // succeeds nothing.
        let own = Stamp {
            version: 1,
            sequence: 2,
            fingerprint: 5,
            parent: 5,
        };
        assert!(!own.succeeds(&own));
        assert!(!Stamp::default().succeeds(&Stamp::default()));
    }

    #[test]
    fn the_selection_rules_follow_content_not_names() {
        let stamp = |sequence: u64, fingerprint: u64, parent: u64| Stamp {
            version: 1,
            sequence,
            fingerprint,
            parent,
        };
        let pick = |copies: &[(Source, Option<Stamp>)]| choose(copies).map(|i| copies[i].0);
        let (t, p, b1, b2) = (
            Source::Temporary,
            Source::Primary,
            Source::Backup(1),
            Source::Backup(2),
        );
        // Rule 1: a temporary written to replace exactly this primary.
        assert_eq!(
            pick(&[(t, Some(stamp(6, 60, 50))), (p, Some(stamp(5, 50, 40)))]),
            Some(t)
        );
        // Rule 2: any other temporary loses to a valid primary, whatever
        // its sequence.
        for primary in [stamp(9, 90, 80), stamp(1, 10, 0), stamp(6, 61, 50)] {
            assert_eq!(
                pick(&[(t, Some(stamp(6, 60, 50))), (p, Some(primary))]),
                Some(p)
            );
        }
        assert_eq!(
            pick(&[(t, Some(Stamp::default())), (p, Some(Stamp::default()))]),
            Some(p)
        );
        // Rule 3: rotation done, final rename not.
        assert_eq!(
            pick(&[
                (t, Some(stamp(6, 60, 50))),
                (b1, Some(stamp(5, 50, 40))),
                (b2, Some(stamp(9, 90, 0)))
            ]),
            Some(t)
        );
        // Rule 4: by version and sequence; equals keep the order.
        assert_eq!(
            pick(&[
                (t, Some(stamp(6, 60, 1))),
                (p, None),
                (b1, Some(stamp(9, 90, 2)))
            ]),
            Some(b1)
        );
        let newer_version = Stamp {
            version: 2,
            ..stamp(1, 5, 0)
        };
        assert_eq!(
            pick(&[(b1, Some(stamp(9, 90, 0))), (b2, Some(newer_version))]),
            Some(b2)
        );
        assert_eq!(
            pick(&[(t, Some(Stamp::default())), (b1, Some(Stamp::default()))]),
            Some(t)
        );
        assert_eq!(pick(&[(t, None), (p, None)]), None);
        assert_eq!(pick(&[]), None);
    }
}
