//! An append-only autosave journal.
//!
//! Writing a whole save every few seconds is expensive; writing nothing
//! between saves loses everything since the last one. A journal sits in
//! between: the game appends a small record for each thing worth
//! keeping (or a periodic delta), each append reaches the file in a
//! single write, and after a crash the records are replayed on top of
//! the last snapshot.
//!
//! ```text
//! file:    magic "RNWJRNL" 0x1A · revision u16 · reserved u16 · app tag [4]
//! record:  payload length u32 · kind u16 · flags u16 · sequence u64 · CRC-32 · payload
//! ```
//!
//! Each record's checksum covers its own header and payload **and the
//! checksum of the record before it**, so the records form a chain: one
//! cannot be dropped, reordered or spliced in from another file without
//! the chain breaking at that point. Reading stops at the first record
//! that does not verify — after a crash that is the record that was
//! being written — and everything before it is intact by construction.
//!
//! [`Journal::compact`] replaces the whole log with a single snapshot
//! record, atomically, so the file does not grow without bound. An
//! append that would take the file past the size [`Journal::open`]
//! reads (1 GiB) is refused with [`SaveError::JournalFull`], so a
//! journal can always be reopened.
//!
//! A tail dropped on open is usually a record cut short by a crash — the
//! normal state after one — and is simply cut off. When the tail holds a
//! *complete* record that does not verify, that is damage (a flipped
//! bit, a spliced file) and the records behind it may be intact: the
//! file as it was is first kept beside the journal as
//! `<name>.damaged.<sequence>` ([`Replay::damaged`]), named for the
//! record where the chain broke so that one damage never overwrites the
//! evidence of another. Failing to keep that copy (a full disk) or to
//! cut the tail never fails the open: the replay is still returned, and
//! the tail is cut before the next append.
//!
//! Each append opens the file, writes, (when durable) forces it to the
//! device and closes it: a few appends a second is cheap, one per frame
//! is not. Batch small changes into one record.

use crate::binary::Writer;
use crate::error::SaveError;
use crate::hash::Crc32;
use renew_platform::fs::{self, FsError};
use std::path::{Path, PathBuf};

const MAGIC: [u8; 8] = *b"RNWJRNL\x1A";
const REVISION: u16 = 1;
const HEADER_LEN: usize = 16;
const RECORD_HEADER_LEN: usize = 20;
const FLAG_SNAPSHOT: u16 = 1;
/// The largest payload one record may carry: 64 MiB.
pub const MAX_PAYLOAD: usize = 64 << 20;
/// The largest journal file [`Journal::open`] will read: 1 GiB.
const MAX_FILE: usize = 1 << 30;

/// One replayed record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalRecord {
    /// The record's position in the journal's history. Sequences are
    /// consecutive and survive compaction.
    pub sequence: u64,
    /// The caller's own tag for what the payload is.
    pub kind: u16,
    /// The payload, as appended.
    pub payload: Vec<u8>,
}

/// What a journal held when it was opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Replay {
    /// The most recent snapshot, if the journal has been compacted.
    pub snapshot: Option<Vec<u8>>,
    /// Every record appended after that snapshot, oldest first.
    pub records: Vec<JournalRecord>,
    /// Bytes at the end of the file that did not form a valid record (a
    /// write cut short by a crash, or damage) and were discarded.
    pub torn_bytes: u64,
    /// Where the file was kept, as it was, before a damaged tail was
    /// dropped (`<name>.damaged.<sequence>`). `None` when nothing was
    /// dropped, when the dropped bytes were only a record cut short (the
    /// usual state after a crash), and when the copy could not be
    /// written.
    pub damaged: Option<PathBuf>,
}

/// An open journal.
#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    app_tag: [u8; 4],
    /// Checksum of the last record (or of the file header), which the
    /// next record's checksum continues from.
    chain: u32,
    next_sequence: u64,
    len_bytes: u64,
    record_count: u64,
    durable: bool,
    /// Set when an append failed part-way: the file may end in a piece
    /// of a record, which must be cut off before anything is appended.
    torn: bool,
    scratch: Vec<u8>,
}

fn header_bytes(app_tag: [u8; 4]) -> Vec<u8> {
    let mut header = Writer::with_capacity(HEADER_LEN);
    header.raw(&MAGIC);
    header.u16(REVISION);
    header.u16(0);
    header.raw(&app_tag);
    header.into_bytes()
}

/// The checksum that links a record to the one before it.
fn record_crc(chain: u32, header: &[u8], payload: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(&chain.to_le_bytes());
    crc.update(header);
    crc.update(payload);
    crc.finish()
}

/// Append one encoded record to `out`; answers its checksum.
fn encode_record(
    out: &mut Vec<u8>,
    chain: u32,
    kind: u16,
    flags: u16,
    sequence: u64,
    payload: &[u8],
) -> u32 {
    let mut header = Writer::from_vec(core::mem::take(out));
    let start = header.len();
    header.u32(u32::try_from(payload.len()).unwrap_or(u32::MAX));
    header.u16(kind);
    header.u16(flags);
    header.u64(sequence);
    let crc = record_crc(
        chain,
        header.as_bytes().get(start..).unwrap_or(&[]),
        payload,
    );
    header.u32(crc);
    header.raw(payload);
    *out = header.into_bytes();
    crc
}

/// Keep `bytes`, a damaged journal as it was, beside `path` under a name
/// no earlier copy has: `<name>.damaged.<sequence>`, or that with `.1` …
/// `.8` after it. `None` when every such name is taken or the copy
/// cannot be written.
fn keep_damaged(path: &Path, bytes: &[u8], sequence: u64) -> Option<PathBuf> {
    let base = format!(".damaged.{sequence}");
    (0..=8_u32)
        .map(|attempt| {
            if attempt == 0 {
                fs::sibling_with_suffix(path, &base)
            } else {
                fs::sibling_with_suffix(path, &format!("{base}.{attempt}"))
            }
        })
        .find(|candidate| matches!(fs::exists(candidate), Ok(false)))
        .filter(|candidate| fs::write_atomic(candidate, bytes).is_ok())
}

/// What reading a journal file's bytes found.
struct Parsed {
    replay: Replay,
    chain: u32,
    next_sequence: u64,
    record_count: u64,
    /// Length of the valid prefix of the file.
    valid_len: usize,
    /// The bytes after the valid prefix hold a complete record that does
    /// not verify (damage), not merely the start of one (a cut-off
    /// write).
    damaged: bool,
}

fn parse(bytes: &[u8], app_tag: [u8; 4]) -> Option<Parsed> {
    let header = bytes.get(..HEADER_LEN)?;
    if header != header_bytes(app_tag) {
        return None;
    }
    let mut crc = Crc32::new();
    crc.update(header);
    let mut parsed = Parsed {
        replay: Replay::default(),
        chain: crc.finish(),
        next_sequence: 0,
        record_count: 0,
        valid_len: HEADER_LEN,
        damaged: false,
    };
    let mut first = true;
    loop {
        let rest = bytes.get(parsed.valid_len..).unwrap_or(&[]);
        let Some(record_header) = rest.first_chunk::<RECORD_HEADER_LEN>() else {
            break;
        };
        let &[
            l0,
            l1,
            l2,
            l3,
            k0,
            k1,
            f0,
            f1,
            s0,
            s1,
            s2,
            s3,
            s4,
            s5,
            s6,
            s7,
            c0,
            c1,
            c2,
            c3,
        ] = record_header;
        let len = u32::from_le_bytes([l0, l1, l2, l3]);
        let kind = u16::from_le_bytes([k0, k1]);
        let flags = u16::from_le_bytes([f0, f1]);
        let sequence = u64::from_le_bytes([s0, s1, s2, s3, s4, s5, s6, s7]);
        let stored_crc = u32::from_le_bytes([c0, c1, c2, c3]);
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        // A write is a prefix of a whole record, so a cut-off one has a
        // true length and too few bytes after it; a power cut can also
        // leave the file longer with only zeros in the new part. Anything
        // else that fails is damage.
        let damage = !rest.iter().all(|&byte| byte == 0);
        if len > MAX_PAYLOAD {
            parsed.damaged = damage;
            break;
        }
        let Some(payload) = RECORD_HEADER_LEN
            .checked_add(len)
            .and_then(|end| rest.get(RECORD_HEADER_LEN..end))
        else {
            break;
        };
        let covered = record_header.get(..RECORD_HEADER_LEN - 4).unwrap_or(&[]);
        if record_crc(parsed.chain, covered, payload) != stored_crc
            || (!first && sequence != parsed.next_sequence)
        {
            parsed.damaged = damage;
            break;
        }
        first = false;
        if flags & FLAG_SNAPSHOT != 0 {
            parsed.replay.snapshot = Some(payload.to_vec());
            parsed.replay.records.clear();
        } else {
            parsed.replay.records.push(JournalRecord {
                sequence,
                kind,
                payload: payload.to_vec(),
            });
        }
        parsed.chain = stored_crc;
        parsed.next_sequence = sequence.wrapping_add(1);
        parsed.record_count += 1;
        parsed.valid_len += RECORD_HEADER_LEN + len;
    }
    parsed.replay.torn_bytes = (bytes.len() - parsed.valid_len) as u64;
    Some(parsed)
}

impl Journal {
    /// Open the journal at `path` for the application identified by
    /// `app_tag`, creating it if it does not exist, and hand back what
    /// it held.
    ///
    /// A tail that does not verify is dropped from the file before
    /// anything new is appended, so new records always continue an
    /// intact chain.
    ///
    /// # Errors
    ///
    /// [`SaveError::JournalHeader`] if the file exists and is not a
    /// journal of this application (it is left untouched), and
    /// [`SaveError::Fs`].
    pub fn open(path: impl Into<PathBuf>, app_tag: [u8; 4]) -> Result<(Self, Replay), SaveError> {
        let path = path.into();
        let bytes = match fs::read_bounded(&path, MAX_FILE) {
            Ok(bytes) => bytes,
            Err(FsError::NotFound { .. }) => {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                let header = header_bytes(app_tag);
                fs::write_atomic(&path, &header)?;
                header
            }
            Err(error) => return Err(error.into()),
        };
        // An empty file is a journal whose very first write was cut
        // short; anything else that does not start with the header
        // belongs to someone else.
        let bytes = if bytes.is_empty() {
            let header = header_bytes(app_tag);
            fs::write_atomic(&path, &header)?;
            header
        } else {
            bytes
        };
        let Some(mut parsed) = parse(&bytes, app_tag) else {
            return Err(SaveError::JournalHeader { path });
        };
        let mut torn = false;
        if parsed.replay.torn_bytes > 0 {
            if parsed.damaged {
                // Keep the file as it was before cutting it back.
                parsed.replay.damaged = keep_damaged(&path, &bytes, parsed.next_sequence);
            }
            // If the cut fails, the next append makes it.
            torn = fs::write_atomic(&path, bytes.get(..parsed.valid_len).unwrap_or(&[])).is_err();
        }
        let journal = Self {
            path,
            app_tag,
            chain: parsed.chain,
            next_sequence: parsed.next_sequence,
            len_bytes: parsed.valid_len as u64,
            record_count: parsed.record_count,
            durable: true,
            torn,
            scratch: Vec::new(),
        };
        Ok((journal, parsed.replay))
    }

    /// Choose whether each append is forced to the storage device
    /// (`true`, the default: survives a power cut) or only handed to the
    /// operating system (`false`: survives a crash of the game, and
    /// spares the device a flush per append).
    pub const fn set_durable(&mut self, durable: bool) {
        self.durable = durable;
    }

    /// The journal's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The journal file's size, in bytes.
    #[must_use]
    pub const fn len_bytes(&self) -> u64 {
        self.len_bytes
    }

    /// How many records the file holds (a snapshot counts as one).
    #[must_use]
    pub const fn record_count(&self) -> u64 {
        self.record_count
    }

    /// The sequence number the next appended record will get.
    #[must_use]
    pub const fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    /// Append one record; answers its sequence number.
    ///
    /// The record reaches the file in a single write, so a crash leaves
    /// either all of it or a tail that the next open discards.
    ///
    /// # Errors
    ///
    /// [`SaveError::JournalRecordTooLarge`] past [`MAX_PAYLOAD`],
    /// [`SaveError::JournalFull`] if the record would take the file past
    /// the size [`open`](Self::open) reads (compact, then append), and
    /// [`SaveError::Fs`]. After a failed write the journal's state is
    /// unchanged and the append may be retried: the next append first
    /// cuts off whatever part of the failed record reached the file.
    pub fn append(&mut self, kind: u16, payload: &[u8]) -> Result<u64, SaveError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(SaveError::JournalRecordTooLarge {
                len: payload.len(),
                limit: MAX_PAYLOAD,
            });
        }
        let grown = self
            .len_bytes
            .saturating_add((RECORD_HEADER_LEN + payload.len()) as u64);
        if grown > MAX_FILE as u64 {
            return Err(SaveError::JournalFull {
                len: grown,
                limit: MAX_FILE as u64,
            });
        }
        if self.torn {
            self.cut_torn_tail()?;
        }
        let sequence = self.next_sequence;
        self.scratch.clear();
        let crc = encode_record(&mut self.scratch, self.chain, kind, 0, sequence, payload);
        let written = if self.durable {
            fs::append_synced(&self.path, &self.scratch)
        } else {
            fs::append(&self.path, &self.scratch)
        };
        if let Err(error) = written {
            // Some of the record may have reached the file. Appending
            // after it would bury every later record behind a piece
            // that never verifies, so the next append repairs first.
            self.torn = true;
            return Err(error.into());
        }
        self.chain = crc;
        self.next_sequence = sequence.wrapping_add(1);
        self.len_bytes += self.scratch.len() as u64;
        self.record_count += 1;
        Ok(sequence)
    }

    /// Cut the file back to the records this journal knows are whole.
    fn cut_torn_tail(&mut self) -> Result<(), SaveError> {
        let bytes = fs::read_bounded(&self.path, MAX_FILE)?;
        let whole = usize::try_from(self.len_bytes).unwrap_or(usize::MAX);
        if bytes.len() > whole {
            fs::write_atomic(&self.path, bytes.get(..whole).unwrap_or(&[]))?;
        }
        self.torn = false;
        Ok(())
    }

    /// Replace the whole log with one snapshot record holding
    /// `snapshot` — the state every record so far adds up to.
    ///
    /// The replacement is atomic: a crash leaves either the old log or
    /// the new one. Sequence numbers carry on from where they were.
    ///
    /// # Errors
    ///
    /// [`SaveError::JournalRecordTooLarge`] past [`MAX_PAYLOAD`], and
    /// [`SaveError::Fs`] (the old log is still in place).
    pub fn compact(&mut self, snapshot: &[u8]) -> Result<(), SaveError> {
        if snapshot.len() > MAX_PAYLOAD {
            return Err(SaveError::JournalRecordTooLarge {
                len: snapshot.len(),
                limit: MAX_PAYLOAD,
            });
        }
        let mut file = header_bytes(self.app_tag);
        let mut crc = Crc32::new();
        crc.update(&file);
        let sequence = self.next_sequence;
        let chain = encode_record(
            &mut file,
            crc.finish(),
            0,
            FLAG_SNAPSHOT,
            sequence,
            snapshot,
        );
        fs::write_atomic(&self.path, &file)?;
        self.torn = false;
        self.chain = chain;
        self.next_sequence = sequence.wrapping_add(1);
        self.len_bytes = file.len() as u64;
        self.record_count = 1;
        Ok(())
    }

    /// Whether the journal has grown past either bound and is due for
    /// [`compact`](Self::compact).
    #[must_use]
    pub const fn should_compact(&self, max_bytes: u64, max_records: u64) -> bool {
        self.len_bytes > max_bytes || self.record_count > max_records
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::testing::Scratch;

    const TAG: [u8; 4] = *b"TEST";

    fn kinds(replay: &Replay) -> Vec<(u64, u16, Vec<u8>)> {
        replay
            .records
            .iter()
            .map(|record| (record.sequence, record.kind, record.payload.clone()))
            .collect()
    }

    #[test]
    fn records_replay_in_order_and_a_torn_tail_is_dropped() {
        let scratch = Scratch::new("journal");
        let path = scratch.0.join("run/auto.journal");
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(replay, Replay::default());
        assert_eq!(journal.append(1, b"spawn").unwrap(), 0);
        journal.set_durable(false);
        assert_eq!(journal.append(2, b"").unwrap(), 1);
        assert_eq!(journal.append(3, &[7; 300]).unwrap(), 2);
        assert_eq!((journal.record_count(), journal.next_sequence()), (3, 3));
        let whole = fs::read(&path).unwrap();
        assert_eq!(whole.len() as u64, journal.len_bytes());
        drop(journal);

        let (_, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(
            kinds(&replay),
            [
                (0, 1, b"spawn".to_vec()),
                (1, 2, vec![]),
                (2, 3, vec![7; 300])
            ]
        );
        assert_eq!(replay.torn_bytes, 0);

        // A crash in the middle of the third append: every cut inside
        // the last record leaves exactly the first two.
        let third_start = whole.len() - (RECORD_HEADER_LEN + 300);
        for cut in [
            third_start + 1,
            third_start + 19,
            third_start + 20,
            whole.len() - 1,
        ] {
            fs::write(&path, &whole[..cut]).unwrap();
            let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
            assert_eq!(replay.records.len(), 2, "cut at {cut}");
            assert_eq!(replay.torn_bytes, (cut - third_start) as u64);
            // An ordinary crash is not damage: no copy of the file.
            assert_eq!(replay.damaged, None, "cut at {cut}");
            // The file was trimmed, and appending continues the chain.
            assert_eq!(fs::file_size(&path).unwrap(), third_start as u64);
            assert_eq!(journal.append(9, b"after").unwrap(), 2);
            drop(journal);
            let (_, replay) = Journal::open(&path, TAG).unwrap();
            assert_eq!(replay.records.len(), 3);
            assert_eq!(replay.records[2].payload, b"after");
        }

        // A power cut can leave zeros where the last record was going.
        let mut zeroed = whole[..third_start].to_vec();
        zeroed.extend_from_slice(&[0; 64]);
        fs::write(&path, &zeroed).unwrap();
        let (_, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!((replay.records.len(), replay.damaged), (2, None));
        assert!(no_damaged_copies(&path));

        // A flipped bit in the first record breaks the chain there:
        // nothing after it is trusted.
        let mut damaged = whole.clone();
        damaged[HEADER_LEN + RECORD_HEADER_LEN + 1] ^= 1;
        fs::write(&path, &damaged).unwrap();
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert!(replay.records.is_empty() && replay.torn_bytes > 0);
        // The file as it was is kept, not destroyed with the tail.
        let kept = replay.damaged.expect("a copy of the damaged file");
        assert_eq!(fs::read(&kept).unwrap(), damaged);
        // A later ordinary crash does not overwrite that evidence, and a
        // second damage at the same place gets a name of its own.
        let after = journal.append(5, b"after").unwrap();
        drop(journal);
        let mut cut = fs::read(&path).unwrap();
        cut.truncate(cut.len() - 3);
        fs::write(&path, &cut).unwrap();
        let (_, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!((replay.records.len(), replay.damaged), (0, None));
        assert_eq!(after, 0);
        fs::write(&path, &damaged).unwrap();
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        let second = replay.damaged.expect("a second copy");
        assert_ne!(second, kept);
        assert_eq!(fs::read(&kept).unwrap(), damaged, "the first copy survives");
        // A journal never grows past what `open` can read back.
        journal.len_bytes = MAX_FILE as u64 - 10;
        assert!(matches!(
            journal.append(1, b"too much"),
            Err(SaveError::JournalFull { .. })
        ));
        drop(journal);

        // A record removed from the middle is noticed too.
        let second_start = HEADER_LEN + RECORD_HEADER_LEN + 5;
        let mut spliced = whole[..second_start].to_vec();
        spliced.extend_from_slice(&whole[third_start..]);
        fs::write(&path, &spliced).unwrap();
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(replay.records.len(), 1);

        // An append that failed part-way (a full disk) leaves a piece of
        // a record behind. The next append cuts it off first, so the
        // record that does get written is not buried behind it.
        fs::append(&path, &[0xAB; 7]).unwrap();
        journal.torn = true;
        let sequence = journal.append(4, b"kept").unwrap();
        assert_eq!(fs::file_size(&path).unwrap(), journal.len_bytes());
        drop(journal);
        let (_, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(replay.torn_bytes, 0);
        let last = replay
            .records
            .last()
            .expect("the record written after the repair");
        assert_eq!(
            (last.sequence, last.payload.as_slice()),
            (sequence, &b"kept"[..])
        );
    }

    /// Whether no `.damaged…` copy sits beside the journal at `path`.
    fn no_damaged_copies(path: &Path) -> bool {
        let dir = path.parent().unwrap();
        fs::read_dir(dir)
            .unwrap()
            .iter()
            .all(|entry| !entry.name.contains(".damaged"))
    }

    #[test]
    fn a_copy_that_cannot_be_kept_never_costs_the_replay() {
        let scratch = Scratch::new("journal-no-room");
        let path = scratch.0.join("auto.journal");
        let (mut journal, _) = Journal::open(&path, TAG).unwrap();
        for kind in 0..4 {
            journal.append(kind, b"record").unwrap();
        }
        drop(journal);
        let mut damaged = fs::read(&path).unwrap();
        let last = damaged.len() - 2;
        damaged[last] ^= 0x10;
        fs::write(&path, &damaged).unwrap();
        // Every name the copy could take is in the way (a directory).
        for suffix in ["", ".1", ".2", ".3", ".4", ".5", ".6", ".7", ".8"]
            .iter()
            .map(|extra| format!(".damaged.3{extra}"))
        {
            fs::create_dir_all(&fs::sibling_with_suffix(&path, &suffix)).unwrap();
        }
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!((replay.records.len(), replay.damaged), (3, None));
        assert_eq!(journal.append(9, b"next").unwrap(), 3);
    }

    #[test]
    fn compaction_replaces_the_log_with_a_snapshot() {
        let scratch = Scratch::new("journal-compact");
        let path = scratch.0.join("auto.journal");
        let (mut journal, _) = Journal::open(&path, TAG).unwrap();
        for index in 0..50_u8 {
            journal.append(1, &[index; 40]).unwrap();
        }
        assert!(journal.should_compact(1024, 1000));
        assert!(!journal.should_compact(1 << 20, 1000));
        let before = journal.len_bytes();
        journal.compact(b"state after fifty records").unwrap();
        assert!(journal.len_bytes() < before / 10);
        assert_eq!((journal.record_count(), journal.next_sequence()), (1, 51));
        journal.append(2, b"one more").unwrap();
        drop(journal);

        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(
            replay.snapshot.as_deref(),
            Some(&b"state after fifty records"[..])
        );
        assert_eq!(kinds(&replay), [(51, 2, b"one more".to_vec())]);
        assert_eq!(journal.next_sequence(), 52);
        assert!(matches!(
            journal.append(1, &vec![0; MAX_PAYLOAD + 1]),
            Err(SaveError::JournalRecordTooLarge { .. })
        ));

        // Somebody else's file is refused and left alone.
        let foreign = scratch.0.join("foreign.journal");
        fs::write(&foreign, b"this is not a journal, it is a text file").unwrap();
        assert!(matches!(
            Journal::open(&foreign, TAG),
            Err(SaveError::JournalHeader { .. })
        ));
        assert!(matches!(
            Journal::open(&path, *b"ELSE"),
            Err(SaveError::JournalHeader { .. })
        ));
        assert_eq!(fs::read(&foreign).unwrap().len(), 40);
    }

    #[test]
    fn an_oversized_record_length_is_damage_and_is_kept_aside() {
        let scratch = Scratch::new("journal-huge");
        let path = scratch.0.join("a.journal");
        let mut bytes = header_bytes(TAG);
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&[0; RECORD_HEADER_LEN - 4]);
        fs::write(&path, &bytes).unwrap();
        let (mut journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(replay.records, []);
        assert_eq!(replay.torn_bytes, RECORD_HEADER_LEN as u64);
        let kept = replay.damaged.expect("damage is kept aside");
        assert_eq!(fs::read(&kept).unwrap(), bytes);
        assert_eq!(fs::read(&path).unwrap(), header_bytes(TAG));
        assert_eq!(journal.append(1, b"x").unwrap(), 0);
    }

    #[test]
    fn an_empty_file_is_a_journal_cut_before_its_header() {
        let scratch = Scratch::new("journal-empty");
        let path = scratch.0.join("a.journal");
        fs::write(&path, b"").unwrap();
        let (journal, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(replay, Replay::default());
        assert_eq!(journal.path(), path.as_path());
        assert_eq!(fs::read(&path).unwrap(), header_bytes(TAG));
    }

    #[test]
    fn a_path_that_cannot_be_read_is_an_error_not_a_new_journal() {
        let scratch = Scratch::new("journal-dir");
        assert!(matches!(
            Journal::open(&scratch.0, TAG),
            Err(SaveError::Fs(_))
        ));
    }

    #[test]
    fn a_failed_append_is_repaired_before_the_next_one() {
        let scratch = Scratch::new("journal-append");
        let path = scratch.0.join("a.journal");
        let (mut journal, _) = Journal::open(&path, TAG).unwrap();
        journal.append(1, b"one").unwrap();
        let whole = fs::read(&path).unwrap();
        // Something that is not a file stands where the journal was.
        fs::remove_file(&path).unwrap();
        fs::create_dir_all(&path).unwrap();
        assert!(matches!(journal.append(2, b"two"), Err(SaveError::Fs(_))));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, &whole).unwrap();
        assert_eq!(journal.append(2, b"two").unwrap(), 1);
        drop(journal);
        let (_, replay) = Journal::open(&path, TAG).unwrap();
        assert_eq!(
            kinds(&replay),
            [(0, 1, b"one".to_vec()), (1, 2, b"two".to_vec())]
        );
    }

    #[test]
    fn a_snapshot_larger_than_a_record_may_be_is_refused() {
        let scratch = Scratch::new("journal-big");
        let (mut journal, _) = Journal::open(scratch.0.join("a.journal"), TAG).unwrap();
        let error = journal.compact(&vec![0; MAX_PAYLOAD + 1]).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "a journal record of {} bytes is over the limit of {MAX_PAYLOAD}",
                MAX_PAYLOAD + 1
            )
        );
    }

    #[test]
    fn files_named_without_a_directory_work_from_the_current_directory() {
        use crate::atomic::AtomicFile;
        let scratch = Scratch::new("relative");
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(&scratch.0).unwrap();
        let outcome = std::panic::catch_unwind(|| {
            let atomic = AtomicFile::new("plain.dat", 1);
            atomic.write(b"first").unwrap();
            atomic.write(b"second").unwrap();
            let (mut journal, _) = Journal::open("plain.journal", TAG).unwrap();
            journal.append(1, b"x").unwrap();
            (
                fs::read(Path::new("plain.dat")).unwrap(),
                fs::read(Path::new("plain.dat.bak1")).unwrap(),
                fs::exists(Path::new("plain.journal")).unwrap(),
            )
        });
        std::env::set_current_dir(before).unwrap();
        let (primary, backup, journal) = outcome.unwrap();
        assert_eq!(
            (primary.as_slice(), backup.as_slice()),
            (&b"second"[..], &b"first"[..])
        );
        assert!(journal);
    }
}
