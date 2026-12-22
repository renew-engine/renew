//! The rollback datagram: its layout, a total reader, and the writer the
//! session uses.
//!
//! One datagram kind carries everything a rollback peer sends to another:
//! who it is, how far it has simulated, how much of the receiver's input
//! it holds, a run of its own input frames the receiver has not yet
//! acknowledged, and optionally one confirmed world digest.
//!
//! | offset | bytes | field |
//! |---|---|---|
//! | 0 | 4 | magic, the ASCII bytes `rnrb` |
//! | 4 | 1 | version, [`VERSION`] |
//! | 5 | 1 | flags: bit 0 set when a digest entry follows; every other bit zero |
//! | 6 | 1 | the sender's seats, as a bit mask; never empty |
//! | 7 | 1 | input width in bytes per seat per frame, `1..=16` |
//! | 8 | 8 | session id |
//! | 16 | 8 | the sender's current frame |
//! | 24 | 8 | ack: how many frames of the receiver's input the sender holds, counted from frame 0 |
//! | 32 | 8 | the first frame of the run |
//! | 40 | 2 | frames in the run |
//! | 42 | 2 | the sender's smoothed frame advantage over the receiver, signed |
//! | 44 | 4 | reserved, zero |
//! | 48 | 16 | digest entry, only when flagged: frame, then digest |
//! | 48 or 64 | rest | the run: frame by frame, each sender seat ascending, `width` bytes each |
//!
//! All integers are little-endian. The reader decides everything the
//! bytes alone can decide (magic, version, flags, widths, counts, exact
//! length); whether the session id, the seats and the frames make sense
//! for this receiver is the session's question, answered by
//! [`super::RollbackSession::receive_packet`].

use crate::codec::{ByteReader, ByteWriter, DecodeError, DecodeErrorKind, EncodeError};
use crate::{MAX_INPUT_BYTES, MTU_FLOOR, PeerId, PeerSet, peers};

/// The first four bytes of every rollback datagram.
pub const MAGIC: [u8; 4] = *b"rnrb";

/// The one format version this build reads and writes.
pub const VERSION: u8 = 1;

/// Bytes before the optional digest entry.
pub const HEADER_BYTES: usize = 48;

/// Bytes of the optional digest entry: a frame and a digest.
pub const DIGEST_ENTRY_BYTES: usize = 16;

/// The largest datagram this protocol writes or accepts.
pub const MAX_PACKET_BYTES: usize = MTU_FLOOR;

/// The most input frames one datagram carries, whatever their width.
pub const MAX_RUN_FRAMES: u16 = 128;

const FLAG_DIGEST: u8 = 1;
const WITH_DIGEST_BYTES: usize = HEADER_BYTES + DIGEST_ENTRY_BYTES;

/// A world digest at a frame: the state after stepping frames `0..frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameDigest {
    /// How many frames had been stepped when the digest was taken.
    pub frame: u64,
    /// The game's digest of its state at that point.
    pub digest: u64,
}

/// The most frames a run may hold for `seats` sender seats of
/// `input_bytes` each, so the datagram stays within [`MAX_PACKET_BYTES`].
///
/// Zero when either argument is zero.
#[must_use]
pub fn max_run_frames(seats: u32, input_bytes: u8, with_digest: bool) -> u16 {
    let fixed = if with_digest {
        WITH_DIGEST_BYTES
    } else {
        HEADER_BYTES
    };
    let room = MAX_PACKET_BYTES.saturating_sub(fixed);
    let per_frame = usize::try_from(seats)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::from(input_bytes));
    let fit = room.checked_div(per_frame).unwrap_or(0);
    u16::try_from(fit).unwrap_or(u16::MAX).min(MAX_RUN_FRAMES)
}

/// The set of seats a mask byte names.
fn seats_of(mask: u8) -> PeerSet {
    peers()
        .filter(|seat| mask.checked_shr(u32::from(seat.index())).unwrap_or(0) & 1 == 1)
        .fold(PeerSet::EMPTY, PeerSet::with)
}

/// A datagram the reader accepted: a validated view over its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    seats: PeerSet,
    sender: PeerId,
    input_bytes: u8,
    session: u64,
    frame: u64,
    ack: u64,
    start: u64,
    count: u16,
    advantage: i16,
    digest: Option<FrameDigest>,
    run: &'a [u8],
}

impl<'a> Packet<'a> {
    /// The seats the sender plays, never empty.
    #[must_use]
    pub const fn seats(&self) -> PeerSet {
        self.seats
    }

    /// The sender's lowest seat, which names the sending peer.
    #[must_use]
    pub const fn sender(&self) -> PeerId {
        self.sender
    }

    /// Input bytes per seat per frame.
    #[must_use]
    pub const fn input_bytes(&self) -> u8 {
        self.input_bytes
    }

    /// The session id the sender is playing.
    #[must_use]
    pub const fn session(&self) -> u64 {
        self.session
    }

    /// The sender's current frame when it wrote the datagram.
    #[must_use]
    pub const fn frame(&self) -> u64 {
        self.frame
    }

    /// How many frames of the receiver's input the sender holds,
    /// contiguously from frame 0.
    #[must_use]
    pub const fn ack(&self) -> u64 {
        self.ack
    }

    /// The first frame of the run.
    #[must_use]
    pub const fn start(&self) -> u64 {
        self.start
    }

    /// Frames in the run.
    #[must_use]
    pub const fn count(&self) -> u16 {
        self.count
    }

    /// The sender's smoothed frame advantage over the receiver.
    #[must_use]
    pub const fn advantage(&self) -> i16 {
        self.advantage
    }

    /// The confirmed digest the sender attached, if any.
    #[must_use]
    pub const fn digest(&self) -> Option<FrameDigest> {
        self.digest
    }

    /// The raw run: frame by frame, each sender seat ascending.
    #[must_use]
    pub const fn run(&self) -> &'a [u8] {
        self.run
    }

    /// The input of `seat` for `frame`, when the run carries it.
    #[must_use]
    pub fn input(&self, frame: u64, seat: PeerId) -> Option<&'a [u8]> {
        if !self.seats.contains(seat) {
            return None;
        }
        let index = frame.checked_sub(self.start)?;
        if index >= u64::from(self.count) {
            return None;
        }
        let width = usize::from(self.input_bytes);
        let rank = self.seats.iter().take_while(|held| *held != seat).count();
        let per_frame = usize::try_from(self.seats.count())
            .ok()?
            .checked_mul(width)?;
        let at = usize::try_from(index)
            .ok()?
            .checked_mul(per_frame)?
            .checked_add(rank.checked_mul(width)?)?;
        self.run.get(at..at.checked_add(width)?)
    }
}

fn mismatch(offset: usize, field: &'static str, expected: u64, found: u64) -> DecodeError {
    DecodeError::new(offset, field, DecodeErrorKind::Mismatch { expected, found })
}

/// Reads one rollback datagram.
///
/// Total over every byte string: it never panics, never allocates, and
/// accepts exactly one spelling of each datagram.
///
/// # Errors
///
/// A [`DecodeError`] naming the field and byte offset: bad magic or
/// version, reserved flag bits or bytes that are not zero, an empty seat
/// mask, a width outside `1..=16`, a run longer than
/// [`max_run_frames`] allows or one whose last frame overflows, a
/// truncated datagram, or bytes after the run.
pub fn read_packet(bytes: &[u8]) -> Result<Packet<'_>, DecodeError> {
    let mut reader = ByteReader::new(bytes);
    let magic = reader.array::<4>("magic")?;
    if magic != MAGIC {
        return Err(mismatch(
            0,
            "magic",
            u32::from_le_bytes(MAGIC).into(),
            u32::from_le_bytes(magic).into(),
        ));
    }
    let at = reader.position();
    let version = reader.u8("version")?;
    if version != VERSION {
        return Err(mismatch(at, "version", VERSION.into(), version.into()));
    }
    let at = reader.position();
    let flags = reader.u8("flags")?;
    if flags & !FLAG_DIGEST != 0 {
        return Err(DecodeError::new(
            at,
            "flags",
            DecodeErrorKind::NonZeroPadding,
        ));
    }
    let mask = reader.u8_in("seats", 1, u8::MAX)?;
    let seats = seats_of(mask);
    let sender = seats.iter().next().ok_or_else(|| {
        reader.error(
            "seats",
            DecodeErrorKind::Malformed {
                reason: "a datagram names at least one sending seat",
            },
        )
    })?;
    let input_bytes = reader.u8_in("input_bytes", 1, MAX_INPUT_BYTES)?;
    let session = reader.u64("session")?;
    let frame = reader.u64("frame")?;
    let ack = reader.u64("ack")?;
    let start_at = reader.position();
    let start = reader.u64("start")?;
    let count_at = reader.position();
    let count = reader.u16("count")?;
    let advantage = i16::from_le_bytes(reader.array::<2>("advantage")?);
    reader.zeros(4, "reserved")?;
    let digest = if flags & FLAG_DIGEST == 0 {
        None
    } else {
        let frame = reader.u64("digest_frame")?;
        let digest = reader.u64("digest")?;
        Some(FrameDigest { frame, digest })
    };
    let ceiling = max_run_frames(seats.count(), input_bytes, digest.is_some());
    if count > ceiling {
        return Err(DecodeError::new(
            count_at,
            "count",
            DecodeErrorKind::OutOfRange {
                value: count.into(),
                min: 0,
                max: ceiling.into(),
            },
        ));
    }
    if start.checked_add(u64::from(count)).is_none() {
        return Err(DecodeError::new(
            start_at,
            "start",
            DecodeErrorKind::OutOfRange {
                value: start,
                min: 0,
                max: u64::MAX.saturating_sub(count.into()),
            },
        ));
    }
    let run_bytes = usize::from(count)
        .saturating_mul(usize::from(input_bytes))
        .saturating_mul(usize::try_from(seats.count()).unwrap_or(usize::MAX));
    let run = reader.bytes(run_bytes, "inputs")?;
    reader.finish("end")?;
    Ok(Packet {
        seats,
        sender,
        input_bytes,
        session,
        frame,
        ack,
        start,
        count,
        advantage,
        digest,
        run,
    })
}

/// Everything before the run, as the session's writer fills it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Header {
    pub(super) seats: PeerSet,
    pub(super) input_bytes: u8,
    pub(super) session: u64,
    pub(super) frame: u64,
    pub(super) ack: u64,
    pub(super) start: u64,
    pub(super) count: u16,
    pub(super) advantage: i16,
    pub(super) digest: Option<FrameDigest>,
}

impl Header {
    /// Writes the header and the digest entry; the caller writes the run.
    pub(super) fn write(&self, out: &mut ByteWriter<'_>) -> Result<(), EncodeError> {
        let flags = if self.digest.is_some() {
            FLAG_DIGEST
        } else {
            0
        };
        out.put_bytes(&MAGIC)?;
        out.put_u8(VERSION)?;
        out.put_u8(flags)?;
        out.put_u8(self.seats.bits())?;
        out.put_u8(self.input_bytes)?;
        out.put_u64(self.session)?;
        out.put_u64(self.frame)?;
        out.put_u64(self.ack)?;
        out.put_u64(self.start)?;
        out.put_u16(self.count)?;
        out.put_bytes(&self.advantage.to_le_bytes())?;
        out.put_zeros(4)?;
        if let Some(entry) = self.digest {
            out.put_u64(entry.frame)?;
            out.put_u64(entry.digest)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    use super::*;

    #[test]
    fn the_run_ceiling_keeps_the_widest_datagram_under_the_floor() {
        for seats in 1..=7u32 {
            for width in 1..=MAX_INPUT_BYTES {
                let frames = usize::from(max_run_frames(seats, width, true));
                assert!(frames >= 1);
                let total = WITH_DIGEST_BYTES + frames * seats as usize * usize::from(width);
                assert!(total <= MAX_PACKET_BYTES, "{seats} seats of {width}");
            }
        }
        assert_eq!(max_run_frames(0, 4, false), 0);
        assert_eq!(max_run_frames(1, 1, false), MAX_RUN_FRAMES);
    }

    #[test]
    fn a_written_header_reads_back() {
        let seat = PeerId::new(2).unwrap();
        let header = Header {
            seats: PeerSet::EMPTY.with(seat).with(PeerId::new(5).unwrap()),
            input_bytes: 3,
            session: 77,
            frame: 1000,
            ack: 990,
            start: 995,
            count: 2,
            advantage: -3,
            digest: Some(FrameDigest {
                frame: 960,
                digest: 0xdead_beef,
            }),
        };
        let mut buf = [0u8; MAX_PACKET_BYTES];
        let mut writer = ByteWriter::new(&mut buf);
        header.write(&mut writer).unwrap();
        writer
            .put_bytes(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
            .unwrap();
        let len = writer.position();
        let packet = read_packet(&buf[..len]).unwrap();
        assert_eq!(packet.sender(), seat);
        assert_eq!(packet.advantage(), -3);
        assert_eq!(packet.digest().unwrap().frame, 960);
        assert_eq!(packet.input(995, seat), Some(&[1u8, 2, 3][..]));
        assert_eq!(
            packet.input(996, PeerId::new(5).unwrap()),
            Some(&[10u8, 11, 12][..])
        );
        assert_eq!(packet.input(997, seat), None);
        assert_eq!(packet.input(995, PeerId::new(1).unwrap()), None);
    }
}
