//! Reliability and channels over unreliable datagrams.
//!
//! A [`Transport`] is one end of a conversation with one remote. It owns
//! no socket and reads no clock: the caller hands it received datagrams
//! with [`Transport::receive_packet`], asks it for datagrams to send with
//! [`Transport::next_packet`], and passes the current time, in
//! microseconds, to both.
//!
//! # What it provides
//!
//! - **Packet acknowledgement.** Every packet carries a 16-bit sequence
//!   number, the newest sequence received from the remote, and a 32-bit
//!   field acknowledging the 32 before it, so each acknowledgement is
//!   repeated in up to 33 packets and survives heavy loss without a
//!   retransmission of its own. Duplicated and very late packets are
//!   recognised and dropped before any of their contents are read.
//! - **Round-trip and jitter estimation** in the manner of RFC 6298: a
//!   smoothed round trip, its mean deviation (the jitter figure), the
//!   minimum, and a retransmission timeout derived from them. The receiver
//!   reports how long it held each acknowledgement, so the estimate does
//!   not include the time a packet waited for the remote's next tick.
//! - **Loss detection** by packet threshold and time threshold, with a
//!   smoothed loss rate. A packet declared lost has its reliable contents
//!   queued for resending at once instead of waiting for the timeout.
//! - **Channels** ([`ChannelKind`]): unreliable, unreliable sequenced
//!   (older messages than the newest delivered are dropped), reliable
//!   unordered (delivered once, as soon as complete) and reliable ordered
//!   (delivered once, in send order).
//! - **Fragmentation.** A message larger than one fragment is split, sent
//!   fragment by fragment and reassembled. Reliable fragments are
//!   acknowledged and resent individually; an unreliable message is
//!   delivered only when every fragment arrives.
//! - **A send budget.** A token bucket limits bytes per second, and
//!   channels share it by strict priority tiers and, inside a tier, by
//!   weighted fair queueing. Unreliable messages may carry a time to live
//!   after which they are dropped rather than sent late.
//! - **Bounded memory.** Every queue and window has a ceiling. Received
//!   data held for reassembly, ordering or delivery is capped, and a
//!   packet that would exceed the cap is left unacknowledged, so the
//!   sender resends it later instead of the receiver growing without
//!   bound.
//!
//! # Wire format
//!
//! Little-endian. A packet is an 11-byte header followed by zero or more
//! chunks, each one message or one fragment of one:
//!
//! | size | field |
//! |---|---|
//! | 2 | sequence |
//! | 1 | flags: bit 0 set when the acknowledgement fields are meaningful; other bits zero |
//! | 2 | newest sequence received |
//! | 4 | acknowledgement bits: bit `i` acknowledges `ack - 1 - i` |
//! | 2 | acknowledgement delay, in units of 16 microseconds |
//!
//! | size | chunk field |
//! |---|---|
//! | 1 | channel index |
//! | 1 | flags: bit 0 set when fragmented; other bits zero |
//! | 2 | message id, per channel |
//! | 2 + 2 | fragment index and fragment count, only when fragmented |
//! | 2 | payload length |
//! | n | payload |
//!
//! Both ends must use the same channel layout and fragment size;
//! [`TransportConfig::layout_digest`] fingerprints exactly the parts that
//! must agree, and the connection handshake refuses a mismatch.

use core::fmt;
use std::collections::VecDeque;

use crate::codec::{ByteReader, ByteWriter, DecodeError, DecodeErrorKind, EncodeError};

/// The default packet size: the 1200-byte path floor the crate assumes
/// ([`crate::MTU_FLOOR`]), less 16 bytes for a prefix the layer above adds
/// (the connection layer's is nine).
pub const DEFAULT_PACKET_BYTES: usize = crate::MTU_FLOOR - 16;

/// The most channels one transport may declare.
pub const MAX_CHANNELS: usize = 16;

/// The most fragments one message may be split into.
pub const MAX_FRAGMENTS: u16 = 256;

/// Bytes in a packet header.
pub const PACKET_HEADER_BYTES: usize = 11;

/// Bytes in an unfragmented chunk header.
pub const CHUNK_HEADER_BYTES: usize = 6;

/// Bytes in a fragment chunk header.
pub const FRAGMENT_HEADER_BYTES: usize = 10;

/// How many messages a reliable channel may have between the oldest one
/// not yet acknowledged and the newest one queued. Message ids are 16
/// bits; the window keeps every comparison between live ids unambiguous.
pub const RELIABLE_WINDOW: u16 = 512;

/// Packets remembered for acknowledgement and loss detection.
const SENT_WINDOW: u16 = 1024;

/// Packets remembered for duplicate detection and acknowledgement.
const RECEIVED_WINDOW: u16 = 1024;

/// Unresolved packets (neither acknowledged nor declared lost) beyond
/// which no new data is sent: the sender waits for the remote to catch up
/// rather than overrun what it can account for.
const MAX_IN_FLIGHT: u16 = SENT_WINDOW - 64;

/// Data packets one instant may produce. An unthrottled sender (a zero
/// send rate) stops here until the clock moves, so it cannot outrun what
/// the receiver acknowledges in one exchange.
const MAX_BURST_PACKETS: u32 = 128;

/// A partial unreliable message this many ids behind the newest id seen on
/// its channel is dropped, and so is a fragment that old: far below the
/// half of the 16-bit space where ids would start to repeat.
const REASSEMBLY_WINDOW: u16 = 1024;

/// A partial unreliable message older than this is dropped.
const REASSEMBLY_TIMEOUT_US: u64 = 5_000_000;

/// Packets resolved (acknowledged or declared lost) per sample of the loss
/// estimate.
const LOSS_BLOCK: u32 = 64;

/// Partially received unreliable messages held per channel.
const REASSEMBLY_SLOTS: usize = 4;

/// The most reliable chunks one packet records for acknowledgement.
const MAX_TRACKED_PER_PACKET: usize = 128;

/// Microseconds per unit of the acknowledgement delay field.
const ACK_DELAY_UNIT_US: u64 = 16;

/// Retransmission timeout before any round trip has been measured.
const INITIAL_RTO_US: u64 = 250_000;

/// Buffers kept for reuse once returned.
const POOL_LIMIT: usize = 256;

/// Reuse bounded storage for both sent and reassembled payloads.
fn recycle(pool: &mut Vec<Vec<u8>>, mut buf: Vec<u8>) {
    if pool.len() < POOL_LIMIT {
        buf.clear();
        pool.push(buf);
    }
}

/// A sentinel for "never sent, or due again now".
const DUE_NOW: u64 = u64::MAX;

/// Whether sequence `a` is newer than `b`, allowing for wrap-around: true
/// when `a` lies less than half the 16-bit space ahead of `b`.
#[must_use]
pub const fn sequence_newer(a: u16, b: u16) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000
}

/// A fixed-capacity ring of entries keyed by 16-bit sequence numbers.
///
/// Inserting a sequence newer than any held forgets every sequence the
/// ring skipped; a sequence older than the ring's reach is refused. The
/// entries are reused in place, so a caller that clears an entry's
/// buffers rather than replacing them allocates nothing in steady state.
#[derive(Clone, Debug)]
pub struct SequenceBuffer<T> {
    /// The sequence each slot holds, or `u32::MAX` when empty.
    sequences: Vec<u32>,
    entries: Vec<T>,
    newest: Option<u16>,
}

const EMPTY_SLOT: u32 = u32::MAX;

impl<T: Default> SequenceBuffer<T> {
    /// A ring of at least `capacity` slots: `capacity` is clamped to
    /// `1..=32768` and rounded up to a power of two, so the ring's slots
    /// line up with the 16-bit sequence space across the wrap.
    #[must_use]
    pub fn new(capacity: u16) -> Self {
        let capacity = usize::from(capacity.clamp(1, 0x8000).next_power_of_two());
        let mut entries = Vec::with_capacity(capacity);
        entries.resize_with(capacity, T::default);
        Self {
            sequences: vec![EMPTY_SLOT; capacity],
            entries,
            newest: None,
        }
    }
}

impl<T> SequenceBuffer<T> {
    /// Number of slots.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }

    fn index(&self, sequence: u16) -> usize {
        usize::from(sequence)
            .checked_rem(self.entries.len())
            .unwrap_or(0)
    }

    /// The newest sequence ever inserted.
    #[must_use]
    pub const fn newest(&self) -> Option<u16> {
        self.newest
    }

    /// Whether `sequence` is too old for the ring to hold or recall.
    #[must_use]
    pub fn is_stale(&self, sequence: u16) -> bool {
        self.newest.is_some_and(|newest| {
            !sequence_newer(sequence, newest)
                && usize::from(newest.wrapping_sub(sequence)) >= self.capacity()
        })
    }

    /// The sequence held in the slot `sequence` would occupy, when that
    /// slot holds a different one.
    #[must_use]
    pub fn occupant(&self, sequence: u16) -> Option<u16> {
        let held = *self.sequences.get(self.index(sequence))?;
        if held == EMPTY_SLOT || held == u32::from(sequence) {
            return None;
        }
        u16::try_from(held).ok()
    }

    /// Claims the slot for `sequence` and returns its entry, which still
    /// holds whatever the slot last held: the caller resets it. Returns
    /// `None` when `sequence` is stale.
    pub fn insert(&mut self, sequence: u16) -> Option<&mut T> {
        if self.is_stale(sequence) {
            return None;
        }
        match self.newest {
            Some(newest) if sequence_newer(sequence, newest) => {
                let gap = usize::from(sequence.wrapping_sub(newest));
                let clear = gap.min(self.capacity());
                let mut s = newest;
                for _ in 0..clear {
                    s = s.wrapping_add(1);
                    let i = self.index(s);
                    if let Some(slot) = self.sequences.get_mut(i) {
                        *slot = EMPTY_SLOT;
                    }
                }
                self.newest = Some(sequence);
            }
            Some(_) => {}
            None => self.newest = Some(sequence),
        }
        let i = self.index(sequence);
        if let Some(slot) = self.sequences.get_mut(i) {
            *slot = u32::from(sequence);
        }
        self.entries.get_mut(i)
    }

    /// Whether `sequence` is held.
    #[must_use]
    pub fn contains(&self, sequence: u16) -> bool {
        self.sequences.get(self.index(sequence)).copied() == Some(u32::from(sequence))
    }

    /// The entry for `sequence`, when held.
    #[must_use]
    pub fn get(&self, sequence: u16) -> Option<&T> {
        if self.contains(sequence) {
            self.entries.get(self.index(sequence))
        } else {
            None
        }
    }

    /// The entry for `sequence`, when held.
    pub fn get_mut(&mut self, sequence: u16) -> Option<&mut T> {
        if self.contains(sequence) {
            let i = self.index(sequence);
            self.entries.get_mut(i)
        } else {
            None
        }
    }

    /// Forgets `sequence`; the entry's contents stay for reuse.
    pub fn remove(&mut self, sequence: u16) {
        if self.contains(sequence) {
            let i = self.index(sequence);
            if let Some(slot) = self.sequences.get_mut(i) {
                *slot = EMPTY_SLOT;
            }
        }
    }
}

/// How a channel delivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChannelKind {
    /// Sent once. May be lost; may arrive out of order relative to other
    /// messages. Never duplicated.
    Unreliable,
    /// Sent once. A message older than the newest one already delivered
    /// on the channel is dropped, so the receiver only ever moves forward.
    UnreliableSequenced,
    /// Resent until acknowledged, delivered exactly once as soon as it is
    /// complete, in any order.
    ReliableUnordered,
    /// Resent until acknowledged, delivered exactly once in send order.
    ReliableOrdered,
}

impl ChannelKind {
    /// Whether messages on this channel are resent until acknowledged.
    #[must_use]
    pub const fn is_reliable(self) -> bool {
        matches!(self, Self::ReliableUnordered | Self::ReliableOrdered)
    }

    const fn tag(self) -> u8 {
        match self {
            Self::Unreliable => 1,
            Self::UnreliableSequenced => 2,
            Self::ReliableUnordered => 3,
            Self::ReliableOrdered => 4,
        }
    }
}

/// One channel's delivery guarantee and sending policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelConfig {
    /// The delivery guarantee. Must match the remote's channel at the same
    /// index.
    pub kind: ChannelKind,
    /// Strict priority tier: every sendable chunk of a lower number goes
    /// before any of a higher number. Local policy; need not match.
    pub priority: u8,
    /// Share of the budget inside a tier, relative to the other channels
    /// in the tier; at least 1. Local policy.
    pub weight: u8,
    /// The most messages that may wait to be sent (and, for a reliable
    /// channel, to be acknowledged). At most [`RELIABLE_WINDOW`] for a
    /// reliable channel. When full, a reliable send is refused and an
    /// unreliable send drops the oldest waiting message.
    pub max_queued: u16,
    /// Unreliable messages that have waited longer than this, in
    /// microseconds, are dropped rather than sent. Zero means no limit.
    /// Ignored on reliable channels.
    pub time_to_live_us: u64,
}

impl ChannelConfig {
    /// A channel of `kind` at priority 0, weight 1, with 256 queued
    /// messages and no time to live.
    #[must_use]
    pub const fn new(kind: ChannelKind) -> Self {
        Self {
            kind,
            priority: 0,
            weight: 1,
            max_queued: 256,
            time_to_live_us: 0,
        }
    }

    /// The same channel at another priority tier.
    #[must_use]
    pub const fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// The same channel with another weight.
    #[must_use]
    pub const fn with_weight(mut self, weight: u8) -> Self {
        self.weight = weight;
        self
    }

    /// The same channel with another queue limit.
    #[must_use]
    pub const fn with_max_queued(mut self, max_queued: u16) -> Self {
        self.max_queued = max_queued;
        self
    }

    /// The same channel with a time to live for unreliable messages.
    #[must_use]
    pub const fn with_time_to_live_us(mut self, time_to_live_us: u64) -> Self {
        self.time_to_live_us = time_to_live_us;
        self
    }
}

/// Everything a [`Transport`] is configured with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportConfig {
    /// The largest packet [`Transport::next_packet`] produces, in bytes.
    /// It must hold a header and one full fragment chunk.
    pub max_packet_bytes: usize,
    /// Payload bytes per fragment. Must match the remote.
    pub fragment_bytes: u16,
    /// The largest message, in bytes; at most `fragment_bytes *`
    /// [`MAX_FRAGMENTS`]. Must match the remote.
    pub max_message_bytes: usize,
    /// Sustained send budget in bytes per second; zero means unlimited.
    pub send_rate_bytes_per_sec: u32,
    /// Largest burst the budget allows after an idle spell, in bytes.
    pub send_burst_bytes: u32,
    /// Ceiling on received data held for reassembly, ordering and
    /// delivery, in bytes.
    pub max_receive_buffer_bytes: usize,
    /// Floor on the retransmission timeout, in microseconds.
    pub min_rto_us: u64,
    /// Ceiling on the retransmission timeout, in microseconds.
    pub max_rto_us: u64,
    /// A packet (possibly empty) is sent when nothing has been sent for
    /// this long, in microseconds, so the remote keeps hearing from us.
    /// Zero disables keepalives.
    pub keepalive_interval_us: u64,
    /// The channels, by index. Kinds must match the remote's.
    pub channels: Vec<ChannelConfig>,
}

impl TransportConfig {
    /// Defaults suitable for a game on the public internet:
    /// [`DEFAULT_PACKET_BYTES`]-byte packets, 1024-byte fragments, 256 KiB messages, 256 KiB/s with a
    /// 32 KiB burst, 4 MiB of receive buffering, a 20 ms to 2 s
    /// retransmission timeout and a 100 ms keepalive.
    #[must_use]
    pub fn new(channels: &[ChannelConfig]) -> Self {
        Self {
            max_packet_bytes: DEFAULT_PACKET_BYTES,
            fragment_bytes: 1024,
            max_message_bytes: 256 * 1024,
            send_rate_bytes_per_sec: 256 * 1024,
            send_burst_bytes: 32 * 1024,
            max_receive_buffer_bytes: 4 * 1024 * 1024,
            min_rto_us: 20_000,
            max_rto_us: 2_000_000,
            keepalive_interval_us: 100_000,
            channels: channels.to_vec(),
        }
    }

    /// A fingerprint of everything both ends must agree on: fragment
    /// size, message ceiling, and each channel's kind, in order.
    #[must_use]
    pub fn layout_digest(&self) -> u64 {
        let mut digest = renew_fixed::Digest::new();
        digest.write_str("renew-net transport layout 1");
        digest.write_u16(self.fragment_bytes);
        digest.write_u64(u64::try_from(self.max_message_bytes).unwrap_or(u64::MAX));
        digest.write_len(self.channels.len());
        for channel in &self.channels {
            digest.write_u8(channel.kind.tag());
        }
        digest.finish()
    }

    /// The most receive buffer one message can claim: its fragments at
    /// full fragment size, or its own length when it is not fragmented.
    #[must_use]
    pub fn max_claim(&self) -> usize {
        let fragment = usize::from(self.fragment_bytes);
        if self.max_message_bytes > fragment {
            self.max_message_bytes
                .div_ceil(fragment.max(1))
                .saturating_mul(fragment)
        } else {
            self.max_message_bytes
        }
    }

    /// Checks every rule [`Transport::new`] enforces.
    ///
    /// # Errors
    /// The first [`TransportConfigError`] found.
    pub fn validate(&self) -> Result<(), TransportConfigError> {
        if self.channels.is_empty() || self.channels.len() > MAX_CHANNELS {
            return Err(TransportConfigError::ChannelCount {
                count: self.channels.len(),
            });
        }
        if self.fragment_bytes == 0 {
            return Err(TransportConfigError::FragmentBytes);
        }
        let needed = PACKET_HEADER_BYTES
            .saturating_add(FRAGMENT_HEADER_BYTES)
            .saturating_add(usize::from(self.fragment_bytes));
        if self.max_packet_bytes < needed {
            return Err(TransportConfigError::PacketTooSmall {
                max_packet_bytes: self.max_packet_bytes,
                needed,
            });
        }
        let ceiling = usize::from(self.fragment_bytes).saturating_mul(usize::from(MAX_FRAGMENTS));
        if self.max_message_bytes > ceiling {
            return Err(TransportConfigError::MessageTooLarge {
                max_message_bytes: self.max_message_bytes,
                ceiling,
            });
        }
        // Room for one largest message per reliable channel (the one each
        // is waiting on) plus one more: the reserve that keeps an ordered
        // channel from filling the buffer with messages it cannot deliver.
        let reliable = self
            .channels
            .iter()
            .filter(|c| c.kind.is_reliable())
            .count();
        let reserve = self.max_claim().saturating_mul(reliable.saturating_add(1));
        if self.max_receive_buffer_bytes < reserve {
            return Err(TransportConfigError::ReceiveBufferTooSmall { needed: reserve });
        }
        if self.min_rto_us == 0 || self.min_rto_us > self.max_rto_us {
            return Err(TransportConfigError::RetransmitBounds);
        }
        for (index, channel) in self.channels.iter().enumerate() {
            if channel.weight == 0 || channel.max_queued == 0 {
                return Err(TransportConfigError::Channel { index });
            }
            if channel.kind.is_reliable() && channel.max_queued > RELIABLE_WINDOW {
                return Err(TransportConfigError::Channel { index });
            }
        }
        Ok(())
    }
}

/// A [`TransportConfig`] that cannot work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportConfigError {
    /// There must be between one and [`MAX_CHANNELS`] channels.
    ChannelCount {
        /// How many were declared.
        count: usize,
    },
    /// The fragment size is zero.
    FragmentBytes,
    /// A packet cannot hold a header and a full fragment.
    PacketTooSmall {
        /// The configured packet size.
        max_packet_bytes: usize,
        /// The smallest that works with the fragment size.
        needed: usize,
    },
    /// The message ceiling needs more than [`MAX_FRAGMENTS`] fragments.
    MessageTooLarge {
        /// The configured ceiling.
        max_message_bytes: usize,
        /// The largest the fragment size allows.
        ceiling: usize,
    },
    /// The receive buffer cannot hold one largest message per reliable
    /// channel plus one more.
    ReceiveBufferTooSmall {
        /// The smallest buffer that works with this layout.
        needed: usize,
    },
    /// The retransmission timeout bounds are zero or inverted.
    RetransmitBounds,
    /// A channel has a zero weight or queue limit, or a reliable channel's
    /// queue limit exceeds [`RELIABLE_WINDOW`].
    Channel {
        /// The channel's index.
        index: usize,
    },
}

impl fmt::Display for TransportConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChannelCount { count } => {
                write!(
                    f,
                    "{count} channels declared; between 1 and {MAX_CHANNELS} are allowed"
                )
            }
            Self::FragmentBytes => f.write_str("fragment size is zero"),
            Self::PacketTooSmall {
                max_packet_bytes,
                needed,
            } => write!(
                f,
                "{max_packet_bytes}-byte packets cannot carry a full fragment; {needed} are needed"
            ),
            Self::MessageTooLarge {
                max_message_bytes,
                ceiling,
            } => write!(
                f,
                "{max_message_bytes}-byte messages exceed the {ceiling}-byte fragment ceiling"
            ),
            Self::ReceiveBufferTooSmall { needed } => write!(
                f,
                "receive buffer needs at least {needed} bytes: one largest message per reliable channel plus one"
            ),
            Self::RetransmitBounds => f.write_str("retransmission timeout bounds are invalid"),
            Self::Channel { index } => write!(f, "channel {index} has an invalid weight or queue"),
        }
    }
}

impl core::error::Error for TransportConfigError {}

/// Why [`Transport::send`] refused a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// No channel has this index.
    NoSuchChannel {
        /// The index given.
        channel: u8,
    },
    /// The message is larger than the configured ceiling.
    TooLarge {
        /// The message's length.
        len: usize,
        /// The ceiling.
        max: usize,
    },
    /// A reliable channel's queue or window is full; try again once the
    /// remote has acknowledged more.
    QueueFull {
        /// The channel.
        channel: u8,
    },
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchChannel { channel } => write!(f, "no channel {channel}"),
            Self::TooLarge { len, max } => {
                write!(f, "{len}-byte message exceeds the {max}-byte ceiling")
            }
            Self::QueueFull { channel } => write!(f, "channel {channel} is full"),
        }
    }
}

impl core::error::Error for SendError {}

/// What became of a received packet that was well formed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketOutcome {
    /// Read, acknowledged, and its contents delivered or buffered.
    Accepted,
    /// A copy of a packet already accepted; ignored.
    Duplicate,
    /// Too old to tell whether it is a duplicate; ignored.
    Stale,
    /// Its acknowledgements were read, but its contents would exceed the
    /// receive buffer, so it was left unacknowledged for the sender to
    /// resend once the application has drained delivered messages.
    Deferred,
}

/// A delivered message, borrowed until the next call to
/// [`Transport::next_message`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivered<'a> {
    /// The channel it arrived on.
    pub channel: u8,
    /// Its bytes.
    pub payload: &'a [u8],
}

/// Counters and estimates. Times are microseconds, rates bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportStats {
    /// Smoothed round-trip time; zero before the first sample.
    pub rtt_us: u64,
    /// Mean deviation of the round-trip time: the jitter estimate.
    pub rtt_variation_us: u64,
    /// Smallest round trip seen.
    pub min_rtt_us: u64,
    /// The most recent round-trip sample.
    pub latest_rtt_us: u64,
    /// The current retransmission timeout.
    pub rto_us: u64,
    /// Smoothed fraction of packets lost, in parts per million.
    pub loss_ppm: u32,
    /// Packets produced.
    pub packets_sent: u64,
    /// Packets accepted.
    pub packets_received: u64,
    /// Sent packets the remote acknowledged.
    pub packets_acked: u64,
    /// Sent packets declared lost, less those later acknowledged.
    pub packets_lost: u64,
    /// Sent packets declared lost and then acknowledged after all: late,
    /// not lost.
    pub packets_spurious: u64,
    /// Received packets dropped as duplicates.
    pub packets_duplicate: u64,
    /// Received packets dropped as too old.
    pub packets_stale: u64,
    /// Received packets left unacknowledged because the receive buffer
    /// was full. Their reliable chunks that fitted were kept; their
    /// unreliable chunks were dropped.
    pub packets_deferred: u64,
    /// Bytes produced.
    pub bytes_sent: u64,
    /// Bytes accepted.
    pub bytes_received: u64,
    /// Smoothed send rate.
    pub send_rate: u64,
    /// Smoothed receive rate.
    pub receive_rate: u64,
    /// Messages accepted by [`Transport::send`].
    pub messages_sent: u64,
    /// Messages delivered to the application.
    pub messages_delivered: u64,
    /// Reliable chunks sent again after a loss or timeout.
    pub chunks_resent: u64,
    /// Unreliable messages dropped before sending: expired or pushed out
    /// of a full queue.
    pub unreliable_dropped: u64,
    /// Received data currently held, in bytes.
    pub receive_buffer_bytes: u64,
}

/// One chunk a sent packet carried that needs acknowledging.
#[derive(Clone, Copy, Debug, Default)]
struct UnitRef {
    channel: u8,
    id: u16,
    fragment: u16,
}

#[derive(Debug, Default)]
struct SentPacket {
    time_us: u64,
    acked: bool,
    lost: bool,
    /// It carried at least one chunk. Only such packets are acknowledged
    /// for their own sake, so only they count towards loss.
    eliciting: bool,
    units: Vec<UnitRef>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ReceivedPacket {
    time_us: u64,
}

/// A message waiting to be sent or acknowledged.
#[derive(Debug, Default)]
struct OutMessage {
    active: bool,
    id: u16,
    buf: Vec<u8>,
    fragments: u16,
    queued_us: u64,
    /// Unreliable: the next fragment to send.
    next_fragment: u16,
    /// Reliable: per fragment, when it was last sent, or `DUE_NOW`.
    last_sent: Vec<u64>,
    /// Reliable: per fragment, whether acknowledged.
    acked: [u64; 4],
    /// Reliable: per fragment, whether it has gone out at least once.
    sent_once: [u64; 4],
    acked_count: u16,
}

impl OutMessage {
    fn fragment_payload(&self, fragment: u16, fragment_bytes: usize) -> &[u8] {
        let start = usize::from(fragment).saturating_mul(fragment_bytes);
        let end = start.saturating_add(fragment_bytes).min(self.buf.len());
        self.buf.get(start..end).unwrap_or(&[])
    }

    fn is_acked(&self, fragment: u16) -> bool {
        bit_get(&self.acked, fragment)
    }
}

fn bit_get(bits: &[u64; 4], index: u16) -> bool {
    let word = usize::from(index >> 6);
    bits.get(word)
        .is_some_and(|w| w & (1u64 << (index & 63)) != 0)
}

fn bit_set(bits: &mut [u64; 4], index: u16) {
    let word = usize::from(index >> 6);
    if let Some(w) = bits.get_mut(word) {
        *w |= 1u64 << (index & 63);
    }
}

/// A message being received.
#[derive(Debug, Default)]
struct InMessage {
    active: bool,
    id: u16,
    buf: Vec<u8>,
    fragments: u16,
    received: [u64; 4],
    received_count: u16,
    len: usize,
    complete: bool,
    delivered: bool,
    /// Bytes this message is charged against the receive buffer.
    charge: usize,
    /// When its first fragment arrived.
    started_us: u64,
}

struct SendChannel {
    config: ChannelConfig,
    next_id: u16,
    /// Reliable: the oldest id not yet fully acknowledged.
    oldest: u16,
    /// Reliable: messages by `id % RELIABLE_WINDOW`.
    window: Vec<OutMessage>,
    /// Unreliable: messages in send order.
    queue: VecDeque<OutMessage>,
    virtual_time: u64,
    bytes_sent: u64,
}

impl SendChannel {
    fn new(config: ChannelConfig) -> Self {
        let mut window = Vec::new();
        if config.kind.is_reliable() {
            window.resize_with(usize::from(RELIABLE_WINDOW), OutMessage::default);
        }
        Self {
            config,
            next_id: 0,
            oldest: 0,
            window,
            queue: VecDeque::with_capacity(usize::from(config.max_queued)),
            virtual_time: 0,
            bytes_sent: 0,
        }
    }

    fn in_window(&self) -> u16 {
        self.next_id.wrapping_sub(self.oldest)
    }

    fn has_pending(&self) -> bool {
        if self.config.kind.is_reliable() {
            self.in_window() > 0
        } else {
            !self.queue.is_empty()
        }
    }

    fn slot(&self, id: u16) -> Option<&OutMessage> {
        self.window
            .get(usize::from(id % RELIABLE_WINDOW))
            .filter(|m| m.active && m.id == id)
    }

    fn slot_mut(&mut self, id: u16) -> Option<&mut OutMessage> {
        self.window
            .get_mut(usize::from(id % RELIABLE_WINDOW))
            .filter(|m| m.active && m.id == id)
    }
}

/// The next chunk a channel would send.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    id: u16,
    fragment: u16,
    fragments: u16,
    len: usize,
}

impl Candidate {
    fn wire_bytes(&self) -> usize {
        let header = if self.fragments > 1 {
            FRAGMENT_HEADER_BYTES
        } else {
            CHUNK_HEADER_BYTES
        };
        header.saturating_add(self.len)
    }
}

#[derive(Debug, Default)]
struct Reassembly {
    message: InMessage,
}

struct ReceiveChannel {
    kind: ChannelKind,
    /// Reliable: the lowest id not yet delivered.
    base: u16,
    window: Vec<InMessage>,
    /// Unreliable: partial messages.
    partial: Vec<Reassembly>,
    /// Sequenced: the newest id delivered.
    newest_delivered: Option<u16>,
    /// Unreliable: the newest id seen, the reference partial messages
    /// age against.
    newest_seen: Option<u16>,
}

impl ReceiveChannel {
    fn new(kind: ChannelKind) -> Self {
        let mut window = Vec::new();
        let mut partial = Vec::new();
        if kind.is_reliable() {
            window.resize_with(usize::from(RELIABLE_WINDOW), InMessage::default);
        } else {
            partial.resize_with(REASSEMBLY_SLOTS, Reassembly::default);
        }
        Self {
            kind,
            base: 0,
            window,
            partial,
            newest_delivered: None,
            newest_seen: None,
        }
    }
}

/// A chunk validated in the first pass over a packet.
#[derive(Clone, Copy, Debug, Default)]
struct ChunkView {
    channel: u8,
    id: u16,
    fragment: u16,
    fragments: u16,
    start: usize,
    len: usize,
    /// Already delivered or otherwise not wanted; skip on apply.
    ignore: bool,
    /// Receive-buffer bytes the chunk would newly claim.
    claim: usize,
    /// It starts the message a reliable channel is waiting on to deliver
    /// anything else.
    base: bool,
}

/// Round-trip estimation in the manner of RFC 6298.
#[derive(Clone, Copy, Debug, Default)]
struct RttEstimator {
    smoothed: u64,
    variation: u64,
    min: u64,
    latest: u64,
    sampled: bool,
}

impl RttEstimator {
    fn sample(&mut self, raw_us: u64, ack_delay_us: u64) {
        self.latest = raw_us;
        if !self.sampled || raw_us < self.min {
            self.min = raw_us;
        }
        // The receiver's holding time is subtracted only when doing so
        // cannot take the sample under the smallest round trip seen.
        let adjusted = if raw_us >= self.min.saturating_add(ack_delay_us) {
            raw_us.saturating_sub(ack_delay_us)
        } else {
            raw_us
        };
        if self.sampled {
            let deviation = self.smoothed.abs_diff(adjusted);
            self.variation = self.variation.saturating_mul(3).saturating_add(deviation) / 4;
            self.smoothed = self.smoothed.saturating_mul(7).saturating_add(adjusted) / 8;
        } else {
            self.smoothed = adjusted;
            self.variation = adjusted / 2;
            self.sampled = true;
        }
    }

    fn rto(&self, min: u64, max: u64) -> u64 {
        if !self.sampled {
            return INITIAL_RTO_US.clamp(min, max);
        }
        self.smoothed
            .saturating_add(self.variation.saturating_mul(4).max(1000))
            .clamp(min, max)
    }
}

/// A smoothed rate over windows of at least a quarter second.
#[derive(Clone, Copy, Debug, Default)]
struct RateMeter {
    window_start_us: Option<u64>,
    window_bytes: u64,
    smoothed: u64,
}

impl RateMeter {
    fn add(&mut self, now_us: u64, bytes: usize) {
        let start = *self.window_start_us.get_or_insert(now_us);
        self.window_bytes = self
            .window_bytes
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        let elapsed = now_us.saturating_sub(start);
        if elapsed >= 250_000 {
            let rate = u128::from(self.window_bytes)
                .saturating_mul(1_000_000)
                .checked_div(u128::from(elapsed))
                .unwrap_or(0);
            let rate = u64::try_from(rate).unwrap_or(u64::MAX);
            self.smoothed = if self.smoothed == 0 {
                rate
            } else {
                self.smoothed.saturating_mul(3).saturating_add(rate) / 4
            };
            self.window_start_us = Some(now_us);
            self.window_bytes = 0;
        }
    }
}

/// One end of a reliable, channelled conversation over unreliable
/// datagrams. See the module documentation.
pub struct Transport {
    config: TransportConfig,
    fragment_bytes: usize,
    send: Vec<SendChannel>,
    receive: Vec<ReceiveChannel>,
    sent: SequenceBuffer<SentPacket>,
    received: SequenceBuffer<ReceivedPacket>,
    next_sequence: u16,
    largest_acked: Option<u16>,
    /// The oldest sent sequence whose fate is not yet known.
    unresolved_from: u16,
    ack_pending: bool,
    last_send_us: Option<u64>,
    last_receive_us: Option<u64>,
    tokens: i64,
    token_remainder: u64,
    last_refill_us: Option<u64>,
    rtt: RttEstimator,
    loss_ppm: u32,
    loss_sampled: bool,
    loss_block_total: u32,
    loss_block_lost: u32,
    /// Extra time, beyond a round trip, before an unacknowledged packet
    /// sent ahead of an acknowledged one is declared lost. Grows when a
    /// loss turns out to have been reordering.
    reorder_window_us: u64,
    /// Received packets with content not yet covered by any
    /// acknowledgement sent.
    pending_acks: Vec<u16>,
    burst_at_us: Option<u64>,
    burst_packets: u32,
    /// The most receive buffer one message can claim.
    max_claim: usize,
    send_meter: RateMeter,
    receive_meter: RateMeter,
    stats: TransportStats,
    held_bytes: usize,
    delivery: VecDeque<(u8, Vec<u8>, usize)>,
    current: Option<(u8, Vec<u8>, usize)>,
    pool: Vec<Vec<u8>>,
    scratch_units: Vec<UnitRef>,
    scratch_chunks: Vec<ChunkView>,
}

impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transport")
            .field("channels", &self.send.len())
            .field("next_sequence", &self.next_sequence)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// A transport with `config`'s channels and limits.
    ///
    /// # Errors
    /// [`TransportConfigError`] when the configuration cannot work.
    pub fn new(config: TransportConfig) -> Result<Self, TransportConfigError> {
        config.validate()?;
        let send = config
            .channels
            .iter()
            .copied()
            .map(SendChannel::new)
            .collect();
        let receive = config
            .channels
            .iter()
            .map(|c| ReceiveChannel::new(c.kind))
            .collect();
        let burst = i64::from(config.send_burst_bytes);
        Ok(Self {
            fragment_bytes: usize::from(config.fragment_bytes),
            send,
            receive,
            sent: SequenceBuffer::new(SENT_WINDOW),
            received: SequenceBuffer::new(RECEIVED_WINDOW),
            next_sequence: 0,
            largest_acked: None,
            unresolved_from: 0,
            ack_pending: false,
            last_send_us: None,
            last_receive_us: None,
            tokens: burst,
            token_remainder: 0,
            last_refill_us: None,
            rtt: RttEstimator::default(),
            loss_ppm: 0,
            loss_sampled: false,
            loss_block_total: 0,
            loss_block_lost: 0,
            reorder_window_us: 1000,
            pending_acks: Vec::with_capacity(usize::from(RECEIVED_WINDOW)),
            burst_at_us: None,
            burst_packets: 0,
            max_claim: config.max_claim(),
            send_meter: RateMeter::default(),
            receive_meter: RateMeter::default(),
            stats: TransportStats::default(),
            held_bytes: 0,
            delivery: VecDeque::new(),
            current: None,
            pool: Vec::new(),
            scratch_units: Vec::with_capacity(MAX_TRACKED_PER_PACKET),
            scratch_chunks: Vec::new(),
            config,
        })
    }

    /// The configuration this transport was built with.
    #[must_use]
    pub const fn config(&self) -> &TransportConfig {
        &self.config
    }

    /// Changes the sustained send budget, in bytes per second (zero means
    /// unlimited).
    pub const fn set_send_rate(&mut self, bytes_per_sec: u32) {
        self.config.send_rate_bytes_per_sec = bytes_per_sec;
    }

    /// Counters and estimates as of the last call.
    #[must_use]
    pub fn stats(&self) -> TransportStats {
        let mut stats = self.stats;
        stats.rtt_us = self.rtt.smoothed;
        stats.rtt_variation_us = self.rtt.variation;
        stats.min_rtt_us = self.rtt.min;
        stats.latest_rtt_us = self.rtt.latest;
        stats.rto_us = self.rto();
        stats.loss_ppm = self.loss_ppm;
        stats.send_rate = self.send_meter.smoothed;
        stats.receive_rate = self.receive_meter.smoothed;
        stats.receive_buffer_bytes = u64::try_from(self.held_bytes).unwrap_or(u64::MAX);
        stats
    }

    /// Bytes sent so far on `channel`, headers included.
    #[must_use]
    pub fn channel_bytes_sent(&self, channel: u8) -> u64 {
        self.send
            .get(usize::from(channel))
            .map_or(0, |c| c.bytes_sent)
    }

    /// Reliable messages sent or queued and not yet fully acknowledged,
    /// across all channels.
    #[must_use]
    pub fn unacked_reliable(&self) -> usize {
        self.send
            .iter()
            .filter(|c| c.config.kind.is_reliable())
            .map(|c| usize::from(c.in_window()))
            .sum()
    }

    /// Unreliable messages still waiting to be sent, across all channels.
    #[must_use]
    pub fn queued_unreliable(&self) -> usize {
        self.send.iter().map(|c| c.queue.len()).sum()
    }

    /// When a packet was last accepted, if ever.
    #[must_use]
    pub const fn last_receive_us(&self) -> Option<u64> {
        self.last_receive_us
    }

    /// When a packet was last produced, if ever.
    #[must_use]
    pub const fn last_send_us(&self) -> Option<u64> {
        self.last_send_us
    }

    fn rto(&self) -> u64 {
        self.rtt.rto(self.config.min_rto_us, self.config.max_rto_us)
    }

    fn take_buffer(&mut self, len: usize) -> Vec<u8> {
        let mut buf = self.pool.pop().unwrap_or_default();
        buf.clear();
        buf.resize(len, 0);
        buf
    }

    fn give_buffer(&mut self, buf: Vec<u8>) {
        recycle(&mut self.pool, buf);
    }

    /// Queues `payload` on `channel`. `now_us` stamps it for the channel's
    /// time to live.
    ///
    /// # Errors
    /// [`SendError`] when the channel does not exist, the message is too
    /// large, or a reliable channel is full.
    pub fn send(&mut self, channel: u8, payload: &[u8], now_us: u64) -> Result<(), SendError> {
        let max = self.config.max_message_bytes;
        if payload.len() > max {
            return Err(SendError::TooLarge {
                len: payload.len(),
                max,
            });
        }
        let fragments = payload.len().div_ceil(self.fragment_bytes).max(1);
        let fragments = u16::try_from(fragments).unwrap_or(MAX_FRAGMENTS);
        let index = usize::from(channel);
        let (reliable, full, tier) = {
            let ch = self
                .send
                .get(index)
                .ok_or(SendError::NoSuchChannel { channel })?;
            let reliable = ch.config.kind.is_reliable();
            let full = reliable && ch.in_window() >= ch.config.max_queued;
            (reliable, full, ch.config.priority)
        };
        if full {
            return Err(SendError::QueueFull { channel });
        }
        // A channel waking from idle joins its tier at the tier's current
        // virtual time, so a long silence does not bank a burst.
        let floor = self
            .send
            .iter()
            .filter(|c| c.config.priority == tier && c.has_pending())
            .map(|c| c.virtual_time)
            .min();
        let mut buf = self.take_buffer(payload.len());
        buf.copy_from_slice(payload);
        let mut evicted = None;
        let ch = self
            .send
            .get_mut(index)
            .ok_or(SendError::NoSuchChannel { channel })?;
        if !ch.has_pending()
            && let Some(floor) = floor
        {
            ch.virtual_time = ch.virtual_time.max(floor);
        }
        let id = ch.next_id;
        ch.next_id = id.wrapping_add(1);
        if reliable {
            if let Some(slot) = ch.window.get_mut(usize::from(id % RELIABLE_WINDOW)) {
                slot.active = true;
                slot.id = id;
                slot.buf = buf;
                slot.fragments = fragments;
                slot.queued_us = now_us;
                slot.next_fragment = 0;
                slot.last_sent.clear();
                slot.last_sent.resize(usize::from(fragments), DUE_NOW);
                slot.acked = [0; 4];
                slot.sent_once = [0; 4];
                slot.acked_count = 0;
            }
        } else {
            if ch.queue.len() >= usize::from(ch.config.max_queued) {
                evicted = ch.queue.pop_front();
            }
            ch.queue.push_back(OutMessage {
                active: true,
                id,
                buf,
                fragments,
                queued_us: now_us,
                ..OutMessage::default()
            });
        }
        if let Some(old) = evicted {
            self.stats.unreliable_dropped = self.stats.unreliable_dropped.saturating_add(1);
            self.give_buffer(old.buf);
        }
        self.stats.messages_sent = self.stats.messages_sent.saturating_add(1);
        Ok(())
    }

    fn refill(&mut self, now_us: u64) {
        let rate = self.config.send_rate_bytes_per_sec;
        let burst = i64::from(self.config.send_burst_bytes);
        let last = *self.last_refill_us.get_or_insert(now_us);
        let elapsed = now_us.saturating_sub(last);
        self.last_refill_us = Some(now_us.max(last));
        if rate == 0 {
            self.tokens = burst;
            return;
        }
        let micro = u128::from(rate)
            .saturating_mul(u128::from(elapsed))
            .saturating_add(u128::from(self.token_remainder));
        let add = i64::try_from(micro / 1_000_000).unwrap_or(i64::MAX);
        self.token_remainder = u64::try_from(micro % 1_000_000).unwrap_or(0);
        self.tokens = self.tokens.saturating_add(add).min(burst);
        if self.tokens >= burst {
            self.token_remainder = 0;
        }
    }

    fn expire_unreliable(&mut self, now_us: u64) {
        let mut dropped = 0u64;
        for ch in &mut self.send {
            let ttl = ch.config.time_to_live_us;
            if ch.config.kind.is_reliable() || ttl == 0 {
                continue;
            }
            while let Some(old) = ch
                .queue
                .pop_front_if(|front| now_us.saturating_sub(front.queued_us) > ttl)
            {
                dropped = dropped.saturating_add(1);
                recycle(&mut self.pool, old.buf);
            }
        }
        self.stats.unreliable_dropped = self.stats.unreliable_dropped.saturating_add(dropped);
    }

    /// The next chunk `ch` would send that fits in `room` bytes.
    fn candidate(
        ch: &SendChannel,
        now_us: u64,
        rto: u64,
        room: usize,
        fragment_bytes: usize,
    ) -> Option<Candidate> {
        if ch.config.kind.is_reliable() {
            let mut id = ch.oldest;
            for _ in 0..ch.in_window() {
                if let Some(m) = ch.slot(id) {
                    for fragment in 0..m.fragments {
                        if m.is_acked(fragment) {
                            continue;
                        }
                        let last = m
                            .last_sent
                            .get(usize::from(fragment))
                            .copied()
                            .unwrap_or(DUE_NOW);
                        if last != DUE_NOW && now_us.saturating_sub(last) < rto {
                            continue;
                        }
                        let candidate = Candidate {
                            id,
                            fragment,
                            fragments: m.fragments,
                            len: m.fragment_payload(fragment, fragment_bytes).len(),
                        };
                        // In order within a channel: the first due chunk
                        // either fits or the channel waits for the next
                        // packet.
                        return (candidate.wire_bytes() <= room).then_some(candidate);
                    }
                }
                id = id.wrapping_add(1);
            }
            None
        } else {
            let m = ch.queue.front()?;
            let candidate = Candidate {
                id: m.id,
                fragment: m.next_fragment,
                fragments: m.fragments,
                len: m.fragment_payload(m.next_fragment, fragment_bytes).len(),
            };
            (candidate.wire_bytes() <= room).then_some(candidate)
        }
    }

    fn any_due(&self, now_us: u64, rto: u64) -> bool {
        let room = self
            .config
            .max_packet_bytes
            .saturating_sub(PACKET_HEADER_BYTES);
        self.send
            .iter()
            .any(|ch| Self::candidate(ch, now_us, rto, room, self.fragment_bytes).is_some())
    }

    /// Produces the next packet to send into `out`, or `None` when there
    /// is nothing to send: no data within the budget, no acknowledgement
    /// owed, and no keepalive due. Call it until it returns `None` once
    /// per tick.
    ///
    /// # Errors
    /// [`EncodeError`] when `out` is shorter than
    /// [`TransportConfig::max_packet_bytes`].
    pub fn next_packet(
        &mut self,
        now_us: u64,
        out: &mut [u8],
    ) -> Result<Option<usize>, EncodeError> {
        let max = self.config.max_packet_bytes;
        let Some(out) = out.get_mut(..max) else {
            return Err(EncodeError {
                needed: max,
                available: out.len(),
            });
        };
        self.refill(now_us);
        self.expire_unreliable(now_us);
        // Time alone can make a packet lost, so look before deciding what
        // to send.
        self.detect_losses(now_us);

        // Received packets an acknowledgement anchored on the newest would
        // not reach are acknowledged first, oldest first, by packets of
        // their own.
        if let Some(anchor) = self.next_ack_anchor() {
            let len = self.emit(now_us, out, Some(anchor), false)?;
            return Ok(Some(len));
        }

        let rto = self.rto();
        let unlimited = self.config.send_rate_bytes_per_sec == 0;
        let in_flight = self.next_sequence.wrapping_sub(self.unresolved_from);
        if self.burst_at_us != Some(now_us) {
            self.burst_at_us = Some(now_us);
            self.burst_packets = 0;
        }
        let data_ready = (unlimited || self.tokens > 0)
            && in_flight < MAX_IN_FLIGHT
            && self.burst_packets < MAX_BURST_PACKETS
            && self.any_due(now_us, rto);
        let interval = self.config.keepalive_interval_us;
        let keepalive_due = interval > 0
            && self
                .last_send_us
                .is_none_or(|last| now_us.saturating_sub(last) >= interval);
        if !data_ready && !self.ack_pending && !keepalive_due {
            return Ok(None);
        }
        let newest = self.received.newest();
        let len = self.emit(now_us, out, newest, data_ready)?;
        if data_ready {
            self.burst_packets = self.burst_packets.saturating_add(1);
        }
        Ok(Some(len))
    }

    /// The anchor for an extra acknowledgement: the newest received
    /// sequence within 32 of the oldest one still unacknowledged, when that
    /// oldest one lies beyond what an acknowledgement of the newest covers.
    fn next_ack_anchor(&mut self) -> Option<u16> {
        let newest = self.received.newest()?;
        let received = &self.received;
        // Forget what the ring can no longer recall.
        self.pending_acks.retain(|s| received.contains(*s));
        let oldest = self
            .pending_acks
            .iter()
            .map(|s| newest.wrapping_sub(*s))
            .max()?;
        if oldest <= 32 {
            return None;
        }
        let floor = oldest.saturating_sub(32);
        self.pending_acks
            .iter()
            .map(|s| newest.wrapping_sub(*s))
            .filter(|behind| *behind >= floor)
            .min()
            .map(|behind| newest.wrapping_sub(behind))
    }

    /// Writes and records one packet acknowledging around `ack`, carrying
    /// data when `with_data` is set.
    fn emit(
        &mut self,
        now_us: u64,
        out: &mut [u8],
        ack: Option<u16>,
        with_data: bool,
    ) -> Result<usize, EncodeError> {
        let sequence = self.next_sequence;
        if let Some(old) = self.sent.occupant(sequence) {
            // Forgotten rather than resent at once: its chunks are already
            // on the retransmission timer, and resending here would let a
            // full window feed itself.
            self.declare_lost(old, false);
        }
        let rto = self.rto();
        let mut w = ByteWriter::new(out);
        self.write_header(&mut w, sequence, ack, now_us)?;
        let mut units = core::mem::take(&mut self.scratch_units);
        units.clear();
        if with_data {
            self.fill(&mut w, now_us, rto, &mut units)?;
        }
        let len = w.position();
        let eliciting = len > PACKET_HEADER_BYTES;
        if let Some(slot) = self.sent.insert(sequence) {
            slot.time_us = now_us;
            slot.acked = false;
            slot.lost = false;
            slot.eliciting = eliciting;
            core::mem::swap(&mut slot.units, &mut units);
        }
        self.scratch_units = units;
        if let Some(ack) = ack {
            // Everything within 32 below the anchor is now reported.
            self.pending_acks.retain(|s| ack.wrapping_sub(*s) > 32);
            if self.received.newest() == Some(ack) {
                self.ack_pending = false;
            }
        }
        self.next_sequence = sequence.wrapping_add(1);
        self.last_send_us = Some(now_us);
        if with_data {
            self.tokens = self
                .tokens
                .saturating_sub(i64::try_from(len).unwrap_or(i64::MAX));
        }
        self.stats.packets_sent = self.stats.packets_sent.saturating_add(1);
        self.stats.bytes_sent = self
            .stats
            .bytes_sent
            .saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
        self.send_meter.add(now_us, len);
        Ok(len)
    }

    fn write_header(
        &self,
        w: &mut ByteWriter<'_>,
        sequence: u16,
        ack: Option<u16>,
        now_us: u64,
    ) -> Result<(), EncodeError> {
        w.put_u16(sequence)?;
        match ack {
            Some(ack) => {
                let mut bits = 0u32;
                for i in 0..32u16 {
                    let s = ack.wrapping_sub(i).wrapping_sub(1);
                    if self.received.contains(s) {
                        bits |= 1u32 << i;
                    }
                }
                let held = self
                    .received
                    .get(ack)
                    .map_or(0, |r| now_us.saturating_sub(r.time_us));
                let delay = u16::try_from(held / ACK_DELAY_UNIT_US).unwrap_or(u16::MAX);
                w.put_u8(1)?;
                w.put_u16(ack)?;
                w.put_u32(bits)?;
                w.put_u16(delay)?;
            }
            None => w.put_zeros(9)?,
        }
        Ok(())
    }

    fn fill(
        &mut self,
        w: &mut ByteWriter<'_>,
        now_us: u64,
        rto: u64,
        units: &mut Vec<UnitRef>,
    ) -> Result<(), EncodeError> {
        let fragment_bytes = self.fragment_bytes;
        loop {
            let room = w.remaining();
            if room < CHUNK_HEADER_BYTES {
                break;
            }
            let mut best: Option<(usize, Candidate)> = None;
            for (index, ch) in self.send.iter().enumerate() {
                if ch.config.kind.is_reliable() && units.len() >= MAX_TRACKED_PER_PACKET {
                    continue;
                }
                let Some(candidate) = Self::candidate(ch, now_us, rto, room, fragment_bytes) else {
                    continue;
                };
                let better = best.is_none_or(|(b, _)| {
                    self.send.get(b).is_none_or(|bc| {
                        (ch.config.priority, ch.virtual_time)
                            < (bc.config.priority, bc.virtual_time)
                    })
                });
                if better {
                    best = Some((index, candidate));
                }
            }
            let Some((index, candidate)) = best else {
                break;
            };
            let channel = u8::try_from(index).unwrap_or(u8::MAX);
            let written = self.write_chunk(w, channel, candidate, now_us, units)?;
            if let Some(ch) = self.send.get_mut(index) {
                let cost = u64::try_from(written)
                    .unwrap_or(u64::MAX)
                    .saturating_mul(256)
                    .checked_div(u64::from(ch.config.weight))
                    .unwrap_or(u64::MAX);
                ch.virtual_time = ch.virtual_time.saturating_add(cost);
                ch.bytes_sent = ch
                    .bytes_sent
                    .saturating_add(u64::try_from(written).unwrap_or(u64::MAX));
            }
        }
        Ok(())
    }

    fn write_chunk(
        &mut self,
        w: &mut ByteWriter<'_>,
        channel: u8,
        candidate: Candidate,
        now_us: u64,
        units: &mut Vec<UnitRef>,
    ) -> Result<usize, EncodeError> {
        let fragment_bytes = self.fragment_bytes;
        let start = w.position();
        let Some(ch) = self.send.get_mut(usize::from(channel)) else {
            return Ok(0);
        };
        let fragmented = candidate.fragments > 1;
        w.put_u8(channel)?;
        w.put_u8(u8::from(fragmented))?;
        w.put_u16(candidate.id)?;
        if fragmented {
            w.put_u16(candidate.fragment)?;
            w.put_u16(candidate.fragments)?;
        }
        w.put_u16(u16::try_from(candidate.len).unwrap_or(u16::MAX))?;
        if ch.config.kind.is_reliable() {
            let mut resent = false;
            if let Some(m) = ch.slot_mut(candidate.id) {
                w.put_bytes(m.fragment_payload(candidate.fragment, fragment_bytes))?;
                resent = bit_get(&m.sent_once, candidate.fragment);
                bit_set(&mut m.sent_once, candidate.fragment);
                if let Some(last) = m.last_sent.get_mut(usize::from(candidate.fragment)) {
                    *last = now_us;
                }
            }
            if resent {
                self.stats.chunks_resent = self.stats.chunks_resent.saturating_add(1);
            }
            units.push(UnitRef {
                channel,
                id: candidate.id,
                fragment: candidate.fragment,
            });
        } else {
            let mut finished = None;
            if let Some(m) = ch.queue.front_mut() {
                w.put_bytes(m.fragment_payload(candidate.fragment, fragment_bytes))?;
                m.next_fragment = m.next_fragment.saturating_add(1);
                if m.next_fragment >= m.fragments {
                    finished = ch.queue.pop_front();
                }
            }
            if let Some(done) = finished {
                self.give_buffer(done.buf);
            }
        }
        Ok(w.position().saturating_sub(start))
    }

    /// Marks a sent packet lost and, when `resend` is set, its
    /// unacknowledged reliable chunks due for resending at once.
    fn declare_lost(&mut self, sequence: u16, resend: bool) {
        let Some(packet) = self.sent.get_mut(sequence) else {
            return;
        };
        if packet.acked || packet.lost {
            return;
        }
        packet.lost = true;
        if !packet.eliciting {
            // An acknowledgement or keepalive that nobody acknowledged:
            // resolved, not lost.
            return;
        }
        let units = core::mem::take(&mut packet.units);
        for unit in units.iter().filter(|_| resend) {
            if let Some(m) = self
                .send
                .get_mut(usize::from(unit.channel))
                .and_then(|ch| ch.slot_mut(unit.id))
                && !m.is_acked(unit.fragment)
                && let Some(last) = m.last_sent.get_mut(usize::from(unit.fragment))
                && *last != DUE_NOW
            {
                *last = DUE_NOW;
            }
        }
        if let Some(packet) = self.sent.get_mut(sequence) {
            packet.units = units;
        }
        self.stats.packets_lost = self.stats.packets_lost.saturating_add(1);
        self.loss_block_lost = self.loss_block_lost.saturating_add(1);
        self.resolve_for_estimate();
    }

    /// Counts one resolved packet towards the loss estimate, and folds a
    /// finished block into it.
    fn resolve_for_estimate(&mut self) {
        self.loss_block_total = self.loss_block_total.saturating_add(1);
        if self.loss_block_total < LOSS_BLOCK {
            return;
        }
        let rate = u64::from(self.loss_block_lost.min(self.loss_block_total))
            .saturating_mul(1_000_000)
            .checked_div(u64::from(self.loss_block_total))
            .unwrap_or(0);
        let rate = u32::try_from(rate).unwrap_or(1_000_000);
        self.loss_ppm = if self.loss_sampled {
            let blended = u64::from(self.loss_ppm)
                .saturating_mul(3)
                .saturating_add(u64::from(rate))
                / 4;
            u32::try_from(blended).unwrap_or(1_000_000)
        } else {
            rate
        };
        self.loss_sampled = true;
        self.loss_block_total = 0;
        self.loss_block_lost = 0;
    }

    fn acknowledge(&mut self, sequence: u16, now_us: u64) -> Option<u64> {
        let packet = self.sent.get_mut(sequence)?;
        if packet.acked {
            return None;
        }
        let was_lost = packet.lost && packet.eliciting;
        let eliciting = packet.eliciting;
        packet.acked = true;
        packet.lost = false;
        let sent_at = packet.time_us;
        let units = core::mem::take(&mut packet.units);
        for unit in &units {
            self.acknowledge_unit(*unit);
        }
        if let Some(packet) = self.sent.get_mut(sequence) {
            packet.units = units;
        }
        self.stats.packets_acked = self.stats.packets_acked.saturating_add(1);
        if was_lost {
            // It was late, not lost: take the loss back, and give
            // reordering more room before the next one is called.
            self.stats.packets_lost = self.stats.packets_lost.saturating_sub(1);
            self.stats.packets_spurious = self.stats.packets_spurious.saturating_add(1);
            self.loss_block_lost = self.loss_block_lost.saturating_sub(1);
            let late_by = now_us
                .saturating_sub(sent_at)
                .saturating_sub(self.rtt.smoothed)
                .saturating_add(1000);
            let ceiling = self.rtt.smoothed.max(1000);
            self.reorder_window_us = self.reorder_window_us.max(late_by).min(ceiling);
        } else if eliciting {
            self.resolve_for_estimate();
        }
        Some(sent_at)
    }

    fn acknowledge_unit(&mut self, unit: UnitRef) {
        let mut released = None;
        if let Some(ch) = self.send.get_mut(usize::from(unit.channel)) {
            if let Some(m) = ch.slot_mut(unit.id)
                && !m.is_acked(unit.fragment)
            {
                bit_set(&mut m.acked, unit.fragment);
                m.acked_count = m.acked_count.saturating_add(1);
                if m.acked_count >= m.fragments {
                    m.active = false;
                    released = Some(core::mem::take(&mut m.buf));
                }
            }
            while ch.in_window() > 0 && ch.slot(ch.oldest).is_none() {
                ch.oldest = ch.oldest.wrapping_add(1);
            }
        }
        if let Some(buf) = released {
            self.give_buffer(buf);
        }
    }

    /// Declares lost every unresolved packet sent before the newest
    /// acknowledged one that has had a round trip plus the reordering
    /// window to be acknowledged and was not. Time, not packet count,
    /// decides, so a fast sender or a reordering path does not turn
    /// lateness into loss.
    fn detect_losses(&mut self, now_us: u64) {
        let Some(largest) = self.largest_acked else {
            return;
        };
        let delay = if self.rtt.sampled {
            self.rtt
                .smoothed
                .max(self.rtt.latest)
                .saturating_add(self.reorder_window_us)
        } else {
            self.rto()
        };
        let mut s = self.unresolved_from;
        while sequence_newer(largest, s) {
            let pending = self
                .sent
                .get(s)
                .filter(|p| !p.acked && !p.lost)
                .map(|p| p.time_us);
            if let Some(sent_at) = pending {
                if now_us.saturating_sub(sent_at) < delay {
                    // Everything after this was sent later still.
                    break;
                }
                self.declare_lost(s, true);
            }
            s = s.wrapping_add(1);
        }
        self.unresolved_from = s;
    }

    /// Reads one received packet.
    ///
    /// # Errors
    /// [`DecodeError`] when the packet is malformed or breaks the
    /// protocol; such a packet changes nothing.
    pub fn receive_packet(
        &mut self,
        now_us: u64,
        packet: &[u8],
    ) -> Result<PacketOutcome, DecodeError> {
        let mut r = ByteReader::new(packet);
        let sequence = r.u16("sequence")?;
        let flags = r.u8_in("header flags", 0, 1)?;
        let ack = r.u16("ack")?;
        let ack_bits = r.u32("ack bits")?;
        let ack_delay = r.u16("ack delay")?;
        if flags == 0 && (ack != 0 || ack_bits != 0 || ack_delay != 0) {
            return Err(DecodeError::new(3, "ack", DecodeErrorKind::NonZeroPadding));
        }
        if self.received.contains(sequence) {
            self.stats.packets_duplicate = self.stats.packets_duplicate.saturating_add(1);
            return Ok(PacketOutcome::Duplicate);
        }
        if self.received.is_stale(sequence) {
            self.stats.packets_stale = self.stats.packets_stale.saturating_add(1);
            return Ok(PacketOutcome::Stale);
        }
        let mut chunks = core::mem::take(&mut self.scratch_chunks);
        chunks.clear();
        if let Err(error) = self.parse_chunks(&mut r, &mut chunks, now_us) {
            self.scratch_chunks = chunks;
            return Err(error);
        }

        if flags == 1 {
            self.read_acks(now_us, ack, ack_bits, ack_delay);
        }
        self.last_receive_us = Some(now_us);
        self.expire_partials(now_us);

        if !self.admits_all(&chunks) {
            // Keep the reliable chunks that fit (the message each channel
            // is waiting on first), drop the unreliable ones, and leave the
            // packet unacknowledged: the sender resends what was not kept,
            // and what was kept is recognised as a duplicate then.
            for chunk in &chunks {
                if !chunk.ignore && self.reliable_chunk_fits(chunk) {
                    let end = chunk.start.saturating_add(chunk.len);
                    let payload = packet.get(chunk.start..end).unwrap_or(&[]);
                    self.apply_chunk(*chunk, payload, now_us);
                }
            }
            self.scratch_chunks = chunks;
            self.stats.packets_deferred = self.stats.packets_deferred.saturating_add(1);
            return Ok(PacketOutcome::Deferred);
        }
        for chunk in &chunks {
            if !chunk.ignore {
                let end = chunk.start.saturating_add(chunk.len);
                let payload = packet.get(chunk.start..end).unwrap_or(&[]);
                self.apply_chunk(*chunk, payload, now_us);
            }
        }
        // A packet that carried nothing needs no acknowledgement of its
        // own; acknowledging it would start an endless exchange of empty
        // packets between two idle ends.
        let eliciting = !chunks.is_empty();
        self.scratch_chunks = chunks;
        if let Some(entry) = self.received.insert(sequence) {
            entry.time_us = now_us;
        }
        if eliciting {
            self.ack_pending = true;
            if self.pending_acks.len() == usize::from(RECEIVED_WINDOW) {
                // A long run of packets that need no ack may even have
                // wrapped the sequence space. Keep only distinct numbers
                // still held by the ring, excluding the one we just added.
                self.pending_acks
                    .retain(|s| *s != sequence && self.received.contains(*s));
                self.pending_acks.sort_unstable();
                self.pending_acks.dedup();
            }
            self.pending_acks.push(sequence);
        }
        self.stats.packets_received = self.stats.packets_received.saturating_add(1);
        self.stats.bytes_received = self
            .stats
            .bytes_received
            .saturating_add(u64::try_from(packet.len()).unwrap_or(u64::MAX));
        self.receive_meter.add(now_us, packet.len());
        Ok(PacketOutcome::Accepted)
    }

    /// Receive buffer held back for the messages reliable channels are
    /// waiting on and have not started receiving: one largest message
    /// each. Nothing else may claim it, so a channel whose buffer has
    /// filled with messages it cannot yet deliver can always take the one
    /// that unblocks it.
    fn reserve(&self) -> usize {
        let waiting = self
            .receive
            .iter()
            .filter(|ch| {
                ch.kind.is_reliable()
                    && !ch
                        .window
                        .get(usize::from(ch.base % RELIABLE_WINDOW))
                        .is_some_and(|m| m.active && m.id == ch.base)
            })
            .count();
        self.max_claim.saturating_mul(waiting)
    }

    /// Whether every new claim in a packet fits: a channel's awaited
    /// message anywhere in the buffer, anything else only outside the
    /// reserve.
    fn admits_all(&self, chunks: &[ChunkView]) -> bool {
        let cap = self.config.max_receive_buffer_bytes;
        let mut reserve = self.reserve();
        let mut held = self.held_bytes;
        for chunk in chunks.iter().filter(|c| !c.ignore && c.claim > 0) {
            let after = held.saturating_add(chunk.claim);
            if chunk.base {
                if after > cap {
                    return false;
                }
                reserve = reserve.saturating_sub(self.max_claim);
            } else if after.saturating_add(reserve) > cap {
                return false;
            }
            held = after;
        }
        true
    }

    /// Whether one chunk of a packet that does not fit whole may still be
    /// kept: reliable, and either claiming nothing new or fitting by the
    /// rule [`Transport::admits_all`] applies.
    fn reliable_chunk_fits(&self, chunk: &ChunkView) -> bool {
        let reliable = self
            .receive
            .get(usize::from(chunk.channel))
            .is_some_and(|ch| ch.kind.is_reliable());
        if !reliable {
            return false;
        }
        if chunk.claim == 0 {
            return true;
        }
        let cap = self.config.max_receive_buffer_bytes;
        let after = self.held_bytes.saturating_add(chunk.claim);
        if chunk.base {
            after <= cap
        } else {
            after.saturating_add(self.reserve()) <= cap
        }
    }

    /// Drops unreliable partial messages that have waited too long.
    fn expire_partials(&mut self, now_us: u64) {
        let Self {
            receive,
            pool,
            held_bytes,
            ..
        } = self;
        for ch in receive.iter_mut().filter(|ch| !ch.kind.is_reliable()) {
            for p in &mut ch.partial {
                if p.message.active
                    && now_us.saturating_sub(p.message.started_us) > REASSEMBLY_TIMEOUT_US
                {
                    p.message.active = false;
                    *held_bytes = held_bytes.saturating_sub(p.message.charge);
                    recycle(pool, core::mem::take(&mut p.message.buf));
                }
            }
        }
    }

    fn read_acks(&mut self, now_us: u64, ack: u16, ack_bits: u32, ack_delay: u16) {
        if let Some(sent_at) = self.acknowledge(ack, now_us) {
            let delay = u64::from(ack_delay).saturating_mul(ACK_DELAY_UNIT_US);
            self.rtt.sample(now_us.saturating_sub(sent_at), delay);
        }
        for i in 0..32u16 {
            if ack_bits & (1u32 << i) != 0 {
                self.acknowledge(ack.wrapping_sub(i).wrapping_sub(1), now_us);
            }
        }
        if self.sent.contains(ack)
            && self
                .largest_acked
                .is_none_or(|largest| sequence_newer(ack, largest))
        {
            self.largest_acked = Some(ack);
        }
        self.detect_losses(now_us);
    }

    /// Validates every chunk without changing anything, recording for each
    /// whether it is wanted and what it would claim.
    fn parse_chunks(
        &self,
        r: &mut ByteReader<'_>,
        chunks: &mut Vec<ChunkView>,
        now_us: u64,
    ) -> Result<(), DecodeError> {
        let fragment_bytes = self.fragment_bytes;
        while !r.is_empty() {
            let at = r.position();
            let channel_count = u8::try_from(self.receive.len()).unwrap_or(u8::MAX);
            let channel = r.u8_in("channel", 0, channel_count.saturating_sub(1))?;
            let fragmented = r.u8_in("chunk flags", 0, 1)? == 1;
            let id = r.u16("message id")?;
            let (fragment, fragments) = if fragmented {
                let fragment = r.u16_in("fragment index", 0, MAX_FRAGMENTS.saturating_sub(1))?;
                let fragments = r.u16_in("fragment count", 2, MAX_FRAGMENTS)?;
                if fragment >= fragments {
                    return Err(DecodeError::new(
                        at,
                        "fragment index",
                        DecodeErrorKind::OutOfRange {
                            value: fragment.into(),
                            min: 0,
                            max: u64::from(fragments).saturating_sub(1),
                        },
                    ));
                }
                (fragment, fragments)
            } else {
                (0, 1)
            };
            let len_at = r.position();
            let len = usize::from(r.u16("payload length")?);
            let last = fragment.saturating_add(1) == fragments;
            let len_ok = if fragmented && !last {
                len == fragment_bytes
            } else if fragmented {
                len >= 1 && len <= fragment_bytes
            } else {
                len <= fragment_bytes
            };
            let total = usize::from(fragments)
                .saturating_sub(1)
                .saturating_mul(fragment_bytes)
                .saturating_add(if last { len } else { 0 });
            if !len_ok || total > self.config.max_message_bytes {
                return Err(DecodeError::new(
                    len_at,
                    "payload length",
                    DecodeErrorKind::Malformed {
                        reason: "fragment length disagrees with the fragment size or message ceiling",
                    },
                ));
            }
            let start = r.position();
            r.bytes(len, "payload")?;
            let mut view = ChunkView {
                channel,
                id,
                fragment,
                fragments,
                start,
                len,
                ignore: false,
                claim: 0,
                base: false,
            };
            view.claim = self.classify(&mut view, at, now_us)?;
            chunks.push(view);
        }
        // The channel tables still describe the world before this packet.
        // Check for conflicting counts *within* it before applying anything.
        // Sort the scratch space in place, then restore wire order. A scan
        // of every earlier chunk per fragment would be quadratic.
        if chunks.len() > 1 && chunks.iter().any(|c| c.fragments > 1) {
            chunks.sort_unstable_by_key(|c| (c.channel, c.id, c.start));
            for pair in chunks.array_windows::<2>() {
                let [a, b] = pair;
                if a.channel == b.channel && a.id == b.id && a.fragments != b.fragments {
                    let header = if b.fragments > 1 {
                        FRAGMENT_HEADER_BYTES
                    } else {
                        CHUNK_HEADER_BYTES
                    };
                    return Err(fragment_count_mismatch(b.start.saturating_sub(header)));
                }
            }
            chunks.sort_unstable_by_key(|c| c.start);
        }
        Ok(())
    }

    /// Decides whether a validated chunk is wanted and how many bytes of
    /// receive buffer it would newly claim, against the channel's state.
    fn classify(&self, view: &mut ChunkView, at: usize, now_us: u64) -> Result<usize, DecodeError> {
        let fragmented = view.fragments > 1;
        let claim = if fragmented {
            usize::from(view.fragments).saturating_mul(self.fragment_bytes)
        } else {
            view.len
        };
        let ch = self
            .receive
            .get(usize::from(view.channel))
            .ok_or(DecodeError::new(
                at,
                "channel",
                DecodeErrorKind::UnknownTag {
                    value: view.channel.into(),
                },
            ))?;
        let id = view.id;
        if ch.kind.is_reliable() {
            let distance = id.wrapping_sub(ch.base);
            if distance >= 0x8000 {
                view.ignore = true;
                return Ok(0);
            }
            if distance >= RELIABLE_WINDOW {
                return Err(DecodeError::new(
                    at,
                    "message id",
                    DecodeErrorKind::Malformed {
                        reason: "reliable message beyond the receive window",
                    },
                ));
            }
            return match ch.window.get(usize::from(id % RELIABLE_WINDOW)) {
                Some(m) if m.active && m.id == id => {
                    if m.fragments != view.fragments {
                        return Err(fragment_count_mismatch(at));
                    }
                    view.ignore = m.complete || bit_get(&m.received, view.fragment);
                    Ok(0)
                }
                _ => {
                    view.base = distance == 0;
                    Ok(claim)
                }
            };
        }
        if !fragmented {
            return Ok(claim);
        }
        let sequenced_stale = ch.kind == ChannelKind::UnreliableSequenced
            && ch
                .newest_delivered
                .is_some_and(|newest| !sequence_newer(id, newest));
        let too_old = ch
            .newest_seen
            .is_some_and(|newest| beyond_reassembly(newest, id));
        if sequenced_stale || too_old {
            view.ignore = true;
            return Ok(0);
        }
        match ch.partial.iter().find(|p| {
            p.message.active
                && p.message.id == id
                && now_us.saturating_sub(p.message.started_us) <= REASSEMBLY_TIMEOUT_US
        }) {
            Some(p) => {
                if p.message.fragments != view.fragments {
                    return Err(fragment_count_mismatch(at));
                }
                view.ignore = bit_get(&p.message.received, view.fragment);
                Ok(0)
            }
            None => Ok(claim),
        }
    }

    fn apply_chunk(&mut self, chunk: ChunkView, payload: &[u8], now_us: u64) {
        let fragment_bytes = self.fragment_bytes;
        let Self {
            receive,
            pool,
            held_bytes,
            delivery,
            ..
        } = self;
        let Some(ch) = receive.get_mut(usize::from(chunk.channel)) else {
            return;
        };
        let mut sink = Sink {
            pool,
            held_bytes,
            delivery,
        };
        if ch.kind.is_reliable() {
            apply_reliable(ch, &mut sink, chunk, payload, fragment_bytes);
            return;
        }
        see_unreliable_id(ch, &mut sink, chunk.id);
        if chunk.fragments == 1 {
            if ch.kind == ChannelKind::UnreliableSequenced {
                let newer = ch
                    .newest_delivered
                    .is_none_or(|newest| sequence_newer(chunk.id, newest));
                if !newer {
                    return;
                }
                ch.newest_delivered = Some(chunk.id);
            }
            let mut buf = sink.take(payload.len());
            buf.copy_from_slice(payload);
            let len = buf.len();
            *sink.held_bytes = sink.held_bytes.saturating_add(len);
            sink.delivery.push_back((chunk.channel, buf, len));
        } else {
            apply_unreliable_fragment(ch, &mut sink, chunk, payload, fragment_bytes, now_us);
        }
    }

    /// The next delivered message, valid until the next call.
    pub fn next_message(&mut self) -> Option<Delivered<'_>> {
        if let Some((_, buf, charge)) = self.current.take() {
            self.held_bytes = self.held_bytes.saturating_sub(charge);
            self.give_buffer(buf);
        }
        let next = self.delivery.pop_front()?;
        self.stats.messages_delivered = self.stats.messages_delivered.saturating_add(1);
        self.current = Some(next);
        self.current.as_ref().map(|(channel, buf, _)| Delivered {
            channel: *channel,
            payload: buf.as_slice(),
        })
    }
}

/// Where received data goes: the buffer pool, the receive-buffer
/// account, and the delivery queue.
struct Sink<'a> {
    pool: &'a mut Vec<Vec<u8>>,
    held_bytes: &'a mut usize,
    delivery: &'a mut VecDeque<(u8, Vec<u8>, usize)>,
}

impl Sink<'_> {
    fn take(&mut self, len: usize) -> Vec<u8> {
        let mut buf = self.pool.pop().unwrap_or_default();
        buf.clear();
        buf.resize(len, 0);
        buf
    }

    fn give(&mut self, buf: Vec<u8>) {
        recycle(self.pool, buf);
    }

    /// Hands a complete message to the application, carrying its charge
    /// against the receive buffer until the application has read it.
    fn deliver(&mut self, channel: u8, m: &mut InMessage) {
        let mut buf = core::mem::take(&mut m.buf);
        buf.truncate(m.len);
        self.delivery.push_back((channel, buf, m.charge));
        m.charge = 0;
        m.delivered = true;
    }
}

fn apply_reliable(
    ch: &mut ReceiveChannel,
    sink: &mut Sink<'_>,
    chunk: ChunkView,
    payload: &[u8],
    fragment_bytes: usize,
) {
    let unordered = ch.kind == ChannelKind::ReliableUnordered;
    // Earlier chunks in this packet may just have completed and
    // retired the same id after the initial classification pass.
    if chunk.id.wrapping_sub(ch.base) >= 0x8000 {
        return;
    }
    let Some(m) = ch.window.get_mut(usize::from(chunk.id % RELIABLE_WINDOW)) else {
        return;
    };
    if !(m.active && m.id == chunk.id) {
        let claim = if chunk.fragments > 1 {
            usize::from(chunk.fragments).saturating_mul(fragment_bytes)
        } else {
            chunk.len
        };
        let buf = sink.take(claim);
        *sink.held_bytes = sink.held_bytes.saturating_add(claim);
        *m = InMessage {
            active: true,
            id: chunk.id,
            buf,
            fragments: chunk.fragments,
            charge: claim,
            ..InMessage::default()
        };
    }
    write_fragment(m, chunk, payload, fragment_bytes);
    if unordered && m.complete && !m.delivered {
        sink.deliver(chunk.channel, m);
    }
    // Slide the window over everything complete at its base, delivering
    // in order on an ordered channel.
    loop {
        let base = ch.base;
        let Some(m) = ch.window.get_mut(usize::from(base % RELIABLE_WINDOW)) else {
            break;
        };
        if !(m.active && m.id == base && m.complete) {
            break;
        }
        if !m.delivered {
            sink.deliver(chunk.channel, m);
        }
        m.active = false;
        ch.base = base.wrapping_add(1);
    }
}

/// Whether `id` lies so far behind `newest` that a partial message with it
/// is abandoned: at least [`REASSEMBLY_WINDOW`] behind, and not merely
/// ahead by wrap-around.
const fn beyond_reassembly(newest: u16, id: u16) -> bool {
    let behind = newest.wrapping_sub(id);
    behind >= REASSEMBLY_WINDOW && behind < 0x8000
}

/// Notes an id arriving on an unreliable channel, and drops every partial
/// message now too far behind it to ever be matched safely: once the
/// 16-bit id wraps, a partial left behind would otherwise be completed by
/// an unrelated message that reuses its id.
fn see_unreliable_id(ch: &mut ReceiveChannel, sink: &mut Sink<'_>, id: u16) {
    let newest = match ch.newest_seen {
        Some(newest) if !sequence_newer(id, newest) => newest,
        _ => id,
    };
    ch.newest_seen = Some(newest);
    for p in &mut ch.partial {
        if p.message.active && beyond_reassembly(newest, p.message.id) {
            p.message.active = false;
            *sink.held_bytes = sink.held_bytes.saturating_sub(p.message.charge);
            sink.give(core::mem::take(&mut p.message.buf));
        }
    }
}

fn apply_unreliable_fragment(
    ch: &mut ReceiveChannel,
    sink: &mut Sink<'_>,
    chunk: ChunkView,
    payload: &[u8],
    fragment_bytes: usize,
    now_us: u64,
) {
    let existing = ch
        .partial
        .iter()
        .position(|p| p.message.active && p.message.id == chunk.id);
    let index = if let Some(index) = existing {
        index
    } else {
        // A free slot, else the one holding the oldest message, measured
        // from the newest id seen; a newcomer older than every held
        // partial is the one dropped.
        let newest = ch.newest_seen.unwrap_or(chunk.id);
        let free = ch.partial.iter().position(|p| !p.message.active);
        let victim = free.or_else(|| {
            let (index, oldest) = ch
                .partial
                .iter()
                .enumerate()
                .map(|(index, p)| (index, newest.wrapping_sub(p.message.id)))
                .max_by_key(|(_, behind)| *behind)?;
            (newest.wrapping_sub(chunk.id) < oldest).then_some(index)
        });
        let Some(index) = victim else {
            return;
        };
        let claim = usize::from(chunk.fragments).saturating_mul(fragment_bytes);
        let buf = sink.take(claim);
        let Some(p) = ch.partial.get_mut(index) else {
            return;
        };
        if p.message.active {
            *sink.held_bytes = sink.held_bytes.saturating_sub(p.message.charge);
            sink.give(core::mem::take(&mut p.message.buf));
        }
        *sink.held_bytes = sink.held_bytes.saturating_add(claim);
        p.message = InMessage {
            active: true,
            id: chunk.id,
            buf,
            fragments: chunk.fragments,
            charge: claim,
            started_us: now_us,
            ..InMessage::default()
        };
        index
    };
    let Some(p) = ch.partial.get_mut(index) else {
        return;
    };
    write_fragment(&mut p.message, chunk, payload, fragment_bytes);
    if !p.message.complete {
        return;
    }
    p.message.active = false;
    sink.deliver(chunk.channel, &mut p.message);
    if ch.kind == ChannelKind::UnreliableSequenced {
        ch.newest_delivered = Some(chunk.id);
        // Anything older than what was just delivered never will be.
        for other in &mut ch.partial {
            if other.message.active && !sequence_newer(other.message.id, chunk.id) {
                other.message.active = false;
                *sink.held_bytes = sink.held_bytes.saturating_sub(other.message.charge);
                sink.give(core::mem::take(&mut other.message.buf));
            }
        }
    }
}

fn fragment_count_mismatch(at: usize) -> DecodeError {
    DecodeError::new(
        at,
        "fragment count",
        DecodeErrorKind::Malformed {
            reason: "fragment count differs from earlier fragments of the same message",
        },
    )
}

/// Copies one fragment into a message being reassembled and marks it
/// complete when every fragment is present.
fn write_fragment(m: &mut InMessage, chunk: ChunkView, payload: &[u8], fragment_bytes: usize) {
    if m.complete || bit_get(&m.received, chunk.fragment) {
        return;
    }
    let start = usize::from(chunk.fragment).saturating_mul(fragment_bytes);
    let end = start.saturating_add(payload.len());
    // The full claim was reserved on the first fragment. The parser
    // checks both the fragment length and the common count before apply.
    if let Some(dst) = m.buf.get_mut(start..end) {
        dst.copy_from_slice(payload);
    }
    bit_set(&mut m.received, chunk.fragment);
    m.received_count = m.received_count.saturating_add(1);
    if chunk.fragment.saturating_add(1) == chunk.fragments {
        m.len = end;
    }
    if m.received_count >= m.fragments {
        m.complete = true;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    use super::*;

    #[test]
    fn pending_acks_stay_bounded_when_only_empty_packets_span_a_wrap() {
        let config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
        let mut t = Transport::new(config).unwrap();
        let mut data = [0u8; PACKET_HEADER_BYTES + CHUNK_HEADER_BYTES + 1];
        data[PACKET_HEADER_BYTES + 4] = 1;
        // Keep 512 pending numbers from an old turn. Only empty packets
        // bridge the gap to a fresh run of the same numbers.
        for sequence in 0..512u16 {
            data[..2].copy_from_slice(&sequence.to_le_bytes());
            t.receive_packet(0, &data).unwrap();
        }
        for sequence in [24_000u16, 48_000] {
            data[..2].copy_from_slice(&sequence.to_le_bytes());
            t.receive_packet(1, &data[..PACKET_HEADER_BYTES]).unwrap();
        }
        for sequence in 0..=512u16 {
            data[..2].copy_from_slice(&sequence.to_le_bytes());
            t.receive_packet(2, &data).unwrap();
        }
        assert!(t.pending_acks.len() <= usize::from(RECEIVED_WINDOW));
    }

    #[test]
    fn sequence_comparison_wraps() {
        assert!(sequence_newer(1, 0));
        assert!(sequence_newer(0, 65535));
        assert!(!sequence_newer(65535, 0));
        assert!(!sequence_newer(5, 5));
        assert!(sequence_newer(0x7fff, 0));
        assert!(!sequence_newer(0x8000, 0));
    }

    #[test]
    fn sequence_buffer_forgets_skipped_and_refuses_stale() {
        let mut buf: SequenceBuffer<u32> = SequenceBuffer::new(8);
        *buf.insert(65534).unwrap() = 1;
        *buf.insert(2).unwrap() = 2;
        assert!(buf.contains(65534));
        assert!(!buf.contains(65535));
        assert!(!buf.contains(0));
        assert_eq!(buf.get(2), Some(&2));
        assert!(buf.insert(65530).is_none(), "eight behind 2 is stale");
        *buf.insert(20).unwrap() = 3;
        assert!(
            !buf.contains(2),
            "a jump past the capacity clears everything"
        );
        assert_eq!(buf.occupant(28), Some(20));
    }

    #[test]
    fn rtt_estimator_follows_rfc_6298() {
        let mut rtt = RttEstimator::default();
        rtt.sample(100_000, 0);
        assert_eq!((rtt.smoothed, rtt.variation), (100_000, 50_000));
        rtt.sample(120_000, 0);
        assert_eq!(rtt.variation, (50_000 * 3 + 20_000) / 4);
        assert_eq!(rtt.smoothed, (100_000 * 7 + 120_000) / 8);
        // The holding delay is subtracted when it cannot undercut the
        // minimum.
        rtt.sample(150_000, 30_000);
        assert_eq!(rtt.latest, 150_000);
        assert!(rtt.smoothed < 105_000);
    }

    #[test]
    fn config_validation_names_the_problem() {
        let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
        assert!(config.validate().is_ok());
        config.max_packet_bytes = 600;
        assert!(matches!(
            config.validate(),
            Err(TransportConfigError::PacketTooSmall { needed: 1045, .. })
        ));
        config.max_packet_bytes = 1200;
        config.channels[0].max_queued = RELIABLE_WINDOW + 1;
        assert_eq!(
            config.validate(),
            Err(TransportConfigError::Channel { index: 0 })
        );
    }

    #[test]
    fn layout_digest_ignores_local_policy() {
        let a = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
        let b = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)
            .with_priority(3)
            .with_weight(9)]);
        let c = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableUnordered)]);
        assert_eq!(a.layout_digest(), b.layout_digest());
        assert_ne!(a.layout_digest(), c.layout_digest());
    }
}
