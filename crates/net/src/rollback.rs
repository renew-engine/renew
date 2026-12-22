//! Rollback netcode for deterministic simulations.
//!
//! Lockstep waits for every input before it steps a frame. Rollback does
//! not: each peer steps ahead on predicted remote inputs, and when the
//! real ones arrive and differ it loads the state it saved before the
//! first wrong frame and steps forward again with what it now knows. The
//! game is reached only through [`RollbackGame`] (save, load, step,
//! digest), so the session never learns what an input or a state means.
//!
//! The session owns no socket and reads no clock. The caller moves bytes
//! with [`RollbackSession::next_packet`] and
//! [`RollbackSession::receive_packet`], and decides when a frame is due.
//! Nothing allocates after [`RollbackSession::new`].
//!
//! # Driving it
//!
//! Once per frame tick:
//!
//! 1. hand every datagram that arrived to `receive_packet`;
//! 2. if `wants_local_input()`, sample each local seat's input for
//!    `next_local_frame()` and pass it to `add_local_input`;
//! 3. call `advance`, which first rolls back if a correction arrived and
//!    then steps one frame, unless the prediction window is full;
//! 4. send `next_packet` to each remote peer.
//!
//! When `recommended_wait_frames()` is non-zero this peer runs ahead of a
//! remote one: skipping that many ticks' steps 2 and 3 (while still
//! exchanging datagrams) lets the other side catch up and keeps rollbacks
//! short.
//!
//! # Inputs
//!
//! - **Delay.** A local input submitted while the session is at frame
//!   `F` is played at frame `F + input_delay`. Frames below `input_delay`
//!   play an all-zero input for every local seat; that input is sent like
//!   any other, so peers need not share a delay.
//! - **Prediction.** A remote seat whose input for a frame has not
//!   arrived is predicted to repeat its last confirmed input (all zero
//!   before any has arrived). Every predicted frame of a seat therefore
//!   used the same value, which is what lets one comparison per arriving
//!   frame find the earliest misprediction.
//! - **Window.** The session steps at most `max_prediction` frames past
//!   the newest frame every seat has confirmed, then stalls until inputs
//!   arrive. A `max_prediction` of zero is delay-based lockstep.
//!
//! # Desync detection
//!
//! Every `digest_interval` frames the session records the game's digest
//! of the state after stepping frames `0..N`, but only once every input
//! of those frames is confirmed, so the value is the one every correct
//! peer must reach. Each datagram carries the newest such digest; a
//! mismatch with a remote's digest for the same frame is reported as a
//! [`DesyncEvent`] naming the frame, both digests and the remote seat.
//!
//! # Not here
//!
//! - Dropping a player mid-session. A disconnect needs every remaining
//!   peer to agree on the frame from which the player's input becomes
//!   neutral, which takes its own agreement round on the wire; until that
//!   exists a peer that stops sending stalls the others at the prediction
//!   window, and the caller decides when to end the session.
//! - Spectators and replays from a recorded input stream.

mod packet;
mod sync;

pub use packet::{
    DIGEST_ENTRY_BYTES, FrameDigest, HEADER_BYTES as INPUT_PACKET_HEADER_BYTES,
    MAGIC as INPUT_PACKET_MAGIC, MAX_PACKET_BYTES, MAX_RUN_FRAMES, Packet,
    VERSION as INPUT_PACKET_VERSION, max_run_frames, read_packet,
};
pub use sync::TIME_SYNC_WINDOW;

use core::fmt;

use renew_fixed::Digest;

use crate::codec::{ByteWriter, DecodeError, EncodeError};
use crate::{MAX_INPUT_BYTES, MAX_PEERS, PeerId, PeerSet};
use packet::Header;
use sync::TimeSync;

const SEATS: usize = MAX_PEERS as usize;
const WIDTH: usize = MAX_INPUT_BYTES as usize;

/// The largest `max_prediction` a session accepts.
pub const MAX_PREDICTION_FRAMES: u8 = 64;

/// The largest `input_delay` a session accepts.
pub const MAX_INPUT_DELAY: u8 = 32;

/// Frames of input each seat keeps. A power of two, comfortably wider
/// than the prediction window plus the delay, so a frame still needed for
/// resimulation or resending is never overwritten.
pub const INPUT_HISTORY: u64 = HISTORY as u64;

/// Confirmed digests kept per peer, counted in digest intervals.
pub const DIGESTS_KEPT: u64 = DIGESTS as u64;

/// Desync events held until [`RollbackSession::poll_desync`] takes them.
pub const DESYNC_QUEUE: usize = 16;

/// The largest wait [`RollbackSession::recommended_wait_frames`] returns.
pub const MAX_RECOMMENDED_WAIT: u32 = 8;

const HISTORY: usize = 256;
const DIGESTS: usize = 128;

const _: () = assert!(
    INPUT_HISTORY.is_power_of_two() && DIGESTS_KEPT.is_power_of_two(),
    "ring slots are masks"
);
const _: () = assert!(
    INPUT_HISTORY > 2 * (MAX_PREDICTION_FRAMES as u64 + MAX_INPUT_DELAY as u64 + 2),
    "the input ring must outlast the prediction window and the delay with room for a peer's lead"
);

#[allow(
    clippy::cast_possible_truncation,
    reason = "masked below INPUT_HISTORY (256) on the same line"
)]
const fn history_slot(frame: u64) -> usize {
    (frame & (INPUT_HISTORY - 1)) as usize
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "masked below DIGESTS_KEPT (128) on the same line"
)]
const fn digest_ring_slot(index: u64) -> usize {
    (index & (DIGESTS_KEPT - 1)) as usize
}

const fn seat_index(seat: PeerId) -> usize {
    seat.index() as usize
}

/// The rules every peer of a session plays by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RollbackConfig {
    /// Seats in the session, `1..=8`; seats are `0..players`.
    pub players: u8,
    /// The seats this machine plays: at least one, all below `players`.
    pub local: PeerSet,
    /// Input bytes per seat per frame, `1..=16`. Every peer must agree.
    pub input_bytes: u8,
    /// Frames between submitting a local input and playing it, at most
    /// [`MAX_INPUT_DELAY`].
    pub input_delay: u8,
    /// Frames the session may step past the newest fully confirmed frame
    /// before it stalls, at most [`MAX_PREDICTION_FRAMES`].
    pub max_prediction: u8,
    /// Frames between confirmed digests, at least 1. Every peer must agree.
    pub digest_interval: u16,
    /// The session id every datagram carries; not zero.
    pub session: u64,
}

impl RollbackConfig {
    /// Checks every field against its range.
    ///
    /// # Errors
    ///
    /// The first [`RollbackConfigError`] found.
    pub fn validate(&self) -> Result<(), RollbackConfigError> {
        if self.players == 0 || self.players > MAX_PEERS {
            return Err(RollbackConfigError::Players {
                players: self.players,
            });
        }
        if self.local.is_empty() {
            return Err(RollbackConfigError::NoLocalSeat);
        }
        let roster = PeerSet::of_count(self.players);
        if let Some(seat) = self.local.without_all(roster).iter().next() {
            return Err(RollbackConfigError::LocalSeatOutsideRoster { seat });
        }
        if self.input_bytes == 0 || self.input_bytes > MAX_INPUT_BYTES {
            return Err(RollbackConfigError::InputBytes {
                input_bytes: self.input_bytes,
            });
        }
        if self.input_delay > MAX_INPUT_DELAY {
            return Err(RollbackConfigError::InputDelay {
                input_delay: self.input_delay,
            });
        }
        if self.max_prediction > MAX_PREDICTION_FRAMES {
            return Err(RollbackConfigError::MaxPrediction {
                max_prediction: self.max_prediction,
            });
        }
        if self.digest_interval == 0 {
            return Err(RollbackConfigError::DigestInterval);
        }
        if self.session == 0 {
            return Err(RollbackConfigError::Session);
        }
        Ok(())
    }

    /// Every seat in the session.
    #[must_use]
    pub const fn roster(&self) -> PeerSet {
        PeerSet::of_count(self.players)
    }

    /// The seats other machines play.
    #[must_use]
    pub const fn remote(&self) -> PeerSet {
        self.roster().without_all(self.local)
    }
}

/// Why a configuration was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollbackConfigError {
    /// `players` is zero or above eight.
    Players {
        /// The value given.
        players: u8,
    },
    /// No local seat was named.
    NoLocalSeat,
    /// A local seat is not below `players`.
    LocalSeatOutsideRoster {
        /// The first such seat.
        seat: PeerId,
    },
    /// `input_bytes` is outside `1..=16`.
    InputBytes {
        /// The value given.
        input_bytes: u8,
    },
    /// `input_delay` is above [`MAX_INPUT_DELAY`].
    InputDelay {
        /// The value given.
        input_delay: u8,
    },
    /// `max_prediction` is above [`MAX_PREDICTION_FRAMES`].
    MaxPrediction {
        /// The value given.
        max_prediction: u8,
    },
    /// `digest_interval` is zero.
    DigestInterval,
    /// `session` is zero.
    Session,
}

impl fmt::Display for RollbackConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Players { players } => write!(f, "{players} players is outside 1..=8"),
            Self::NoLocalSeat => f.write_str("no local seat"),
            Self::LocalSeatOutsideRoster { seat } => {
                write!(f, "local seat {} is not in the roster", seat.index())
            }
            Self::InputBytes { input_bytes } => {
                write!(f, "input width {input_bytes} is outside 1..=16")
            }
            Self::InputDelay { input_delay } => {
                write!(f, "input delay {input_delay} is above {MAX_INPUT_DELAY}")
            }
            Self::MaxPrediction { max_prediction } => write!(
                f,
                "prediction window {max_prediction} is above {MAX_PREDICTION_FRAMES}"
            ),
            Self::DigestInterval => f.write_str("digest interval is zero"),
            Self::Session => f.write_str("session id is zero"),
        }
    }
}

impl core::error::Error for RollbackConfigError {}

/// Whether a seat's input for a frame is real or a guess.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputStatus {
    /// The seat's real input.
    Confirmed,
    /// A prediction: the seat's last confirmed input, repeated.
    Predicted,
}

/// Every seat's input for one frame, ascending by seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInputs {
    players: u8,
    input_bytes: u8,
    confirmed: PeerSet,
    bytes: [[u8; WIDTH]; SEATS],
}

impl FrameInputs {
    /// All-zero, all-confirmed inputs for `players` seats of
    /// `input_bytes` each, for a caller stepping a game outside a session
    /// (an offline reference run or a replay). `None` when either is out
    /// of range.
    #[must_use]
    pub fn new(players: u8, input_bytes: u8) -> Option<Self> {
        let valid =
            (1..=MAX_PEERS).contains(&players) && (1..=MAX_INPUT_BYTES).contains(&input_bytes);
        valid.then_some(Self {
            players,
            input_bytes,
            confirmed: PeerSet::of_count(players),
            bytes: [[0; WIDTH]; SEATS],
        })
    }

    /// Replaces one seat's input with confirmed `bytes`. False when the
    /// seat is not in the frame or the width is wrong.
    pub fn set_input(&mut self, seat: PeerId, bytes: &[u8]) -> bool {
        if seat.index() >= self.players || bytes.len() != usize::from(self.input_bytes) {
            return false;
        }
        let Some(slot) = self.bytes.get_mut(seat_index(seat)) else {
            return false;
        };
        *slot = widen(bytes);
        self.confirmed = self.confirmed.with(seat);
        true
    }

    /// Seats in the frame.
    #[must_use]
    pub const fn players(&self) -> u8 {
        self.players
    }

    /// One seat's input, exactly `input_bytes` wide.
    #[must_use]
    pub fn input(&self, seat: PeerId) -> Option<&[u8]> {
        if seat.index() >= self.players {
            return None;
        }
        self.bytes
            .get(seat_index(seat))?
            .get(..usize::from(self.input_bytes))
    }

    /// Whether a seat's input is real or predicted.
    #[must_use]
    pub const fn status(&self, seat: PeerId) -> Option<InputStatus> {
        if seat.index() >= self.players {
            None
        } else if self.confirmed.contains(seat) {
            Some(InputStatus::Confirmed)
        } else {
            Some(InputStatus::Predicted)
        }
    }

    /// The seats whose input is real.
    #[must_use]
    pub const fn confirmed(&self) -> PeerSet {
        self.confirmed
    }

    /// Whether every seat's input is real.
    #[must_use]
    pub fn all_confirmed(&self) -> bool {
        self.confirmed == PeerSet::of_count(self.players)
    }

    /// Every seat's input and status, ascending by seat.
    pub fn iter(&self) -> impl Iterator<Item = (PeerId, &[u8], InputStatus)> {
        PeerSet::of_count(self.players)
            .iter()
            .filter_map(|seat| Some((seat, self.input(seat)?, self.status(seat)?)))
    }
}

/// Copies up to [`MAX_INPUT_BYTES`] bytes into a zero-padded slot.
fn widen(bytes: &[u8]) -> [u8; WIDTH] {
    let mut slot = [0u8; WIDTH];
    for (to, from) in slot.iter_mut().zip(bytes) {
        *to = *from;
    }
    slot
}

/// The caller's simulation, as the session drives it.
///
/// `step` must be a pure function of the loaded state, the frame number
/// and the inputs, or peers will diverge and the digests will say so.
pub trait RollbackGame {
    /// One saved copy of everything `step` reads or writes.
    type Saved;

    /// Copies the current state into `into`, reusing its storage.
    fn save(&self, into: &mut Self::Saved);

    /// Restores the state saved in `from`.
    fn load(&mut self, from: &Self::Saved);

    /// Steps one frame with every seat's input.
    fn step(&mut self, frame: u64, inputs: &FrameInputs);

    /// A digest of the current state, equal on every peer whose state is
    /// equal.
    fn digest(&self) -> u64;
}

/// Why `advance` did not step a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
    /// The session is `max_prediction` frames past the newest frame
    /// whose inputs are all confirmed.
    PredictionWindow {
        /// Frames below this have every seat's real input.
        confirmed: u64,
    },
    /// A remote peer has acknowledged so little of this peer's input that
    /// the next local input would overwrite one it still needs resent.
    Unacknowledged {
        /// Frames of local input the slowest remote peer holds.
        acked: u64,
    },
}

/// What one call to `advance` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdvanceReport {
    /// The session's frame afterwards: frames stepped so far.
    pub frame: u64,
    /// Why no frame was stepped, or `None` when one was.
    pub stall: Option<Stall>,
    /// Frames resimulated by a rollback in this call, zero for none.
    pub rollback_depth: u64,
    /// Whether the frame stepped used at least one predicted input.
    pub predicted: bool,
}

impl AdvanceReport {
    /// Whether a new frame was stepped.
    #[must_use]
    pub const fn stepped(&self) -> bool {
        self.stall.is_none()
    }
}

/// A confirmed digest that disagreed with a remote peer's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesyncEvent {
    /// The frame count at which both digests were taken.
    pub frame: u64,
    /// This peer's digest.
    pub local: u64,
    /// The remote peer's digest.
    pub remote: u64,
    /// The remote peer, by its lowest seat.
    pub peer: PeerId,
}

/// Counters for a driver to report. Nothing here affects the simulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RollbackStats {
    /// Frames stepped forward (not counting resimulation).
    pub frames_advanced: u64,
    /// Forward steps that used at least one predicted input.
    pub predicted_frames: u64,
    /// Rollbacks performed.
    pub rollbacks: u64,
    /// Frames resimulated across every rollback: the total depth.
    pub resimulated_frames: u64,
    /// The deepest single rollback.
    pub max_rollback_depth: u64,
    /// Calls to `advance` that stalled.
    pub stalls: u64,
    /// Datagrams written by `next_packet`.
    pub packets_sent: u64,
    /// Datagrams accepted by `receive_packet`.
    pub packets_received: u64,
    /// Datagrams refused by `receive_packet`.
    pub packets_refused: u64,
    /// Remote input frames dropped because they ran past the input ring;
    /// they are resent until acknowledged.
    pub frames_beyond_window: u64,
    /// Digest pairs compared.
    pub digests_compared: u64,
    /// Digest pairs that disagreed.
    pub desyncs: u64,
    /// Desync events dropped because the queue was full.
    pub desyncs_dropped: u64,
}

/// Why a call into the session was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollbackError {
    /// The seat is not one this machine plays.
    NotLocal {
        /// The seat named.
        seat: PeerId,
    },
    /// The seat is not one another machine plays.
    NotRemote {
        /// The seat named.
        seat: PeerId,
    },
    /// The input is not `input_bytes` wide.
    WrongWidth {
        /// The width given.
        found: usize,
        /// The configured width.
        expected: u8,
    },
    /// This seat's input for the frame is already in.
    AlreadySubmitted {
        /// The seat.
        seat: PeerId,
        /// The frame the input was for.
        frame: u64,
    },
    /// `advance` was called before every local seat's input was in.
    MissingLocalInput {
        /// The first seat missing.
        seat: PeerId,
        /// The frame its input is owed for.
        frame: u64,
    },
    /// The state saved before a rollback target is gone. The prediction
    /// window makes this unreachable for a session used as documented.
    StateUnavailable {
        /// The frame the rollback needed.
        frame: u64,
    },
    /// The output buffer cannot hold a datagram header.
    Encode(EncodeError),
}

impl fmt::Display for RollbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLocal { seat } => write!(f, "seat {} is not local", seat.index()),
            Self::NotRemote { seat } => write!(f, "seat {} is not remote", seat.index()),
            Self::WrongWidth { found, expected } => {
                write!(f, "input is {found} bytes, the session uses {expected}")
            }
            Self::AlreadySubmitted { seat, frame } => write!(
                f,
                "seat {} already has an input for frame {frame}",
                seat.index()
            ),
            Self::MissingLocalInput { seat, frame } => {
                write!(f, "seat {} has no input for frame {frame}", seat.index())
            }
            Self::StateUnavailable { frame } => {
                write!(f, "no saved state for frame {frame}")
            }
            Self::Encode(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for RollbackError {}

/// Why a datagram was refused. A refused datagram changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    /// The bytes are not a well-formed datagram.
    Decode(DecodeError),
    /// Another session's datagram.
    WrongSession {
        /// This session's id.
        expected: u64,
        /// The datagram's.
        found: u64,
    },
    /// The input width differs from this session's.
    WrongWidth {
        /// This session's width.
        expected: u8,
        /// The datagram's.
        found: u8,
    },
    /// A sender seat that is not in this session's roster.
    UnknownSeat {
        /// The first such seat.
        seat: PeerId,
    },
    /// A sender seat this machine plays.
    NotRemote {
        /// The first such seat.
        seat: PeerId,
    },
    /// The sender's seats differ from the ones first seen from it, or
    /// claim a seat another peer plays.
    SeatsChanged {
        /// The seat in conflict.
        seat: PeerId,
    },
    /// The sender acknowledges local input this peer never sent.
    AckBeyondSent {
        /// The acknowledgement.
        ack: u64,
        /// Frames of local input that exist.
        sent: u64,
    },
    /// The run starts after the first frame this peer is missing.
    Gap {
        /// The seat.
        seat: PeerId,
        /// The run's first frame.
        start: u64,
        /// The first frame this peer is missing for the seat.
        expected: u64,
    },
    /// The run carries an input that differs from one already confirmed.
    Contradiction {
        /// The seat.
        seat: PeerId,
        /// The frame.
        frame: u64,
    },
    /// The digest entry is not on a digest frame.
    DigestOffGrid {
        /// The frame named.
        frame: u64,
    },
    /// The digest differs from one the same peer sent for the same frame.
    DigestContradiction {
        /// The frame named.
        frame: u64,
    },
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => error.fmt(f),
            Self::WrongSession { expected, found } => {
                write!(f, "session {found:#x}, expected {expected:#x}")
            }
            Self::WrongWidth { expected, found } => {
                write!(f, "input width {found}, expected {expected}")
            }
            Self::UnknownSeat { seat } => write!(f, "seat {} is not in the roster", seat.index()),
            Self::NotRemote { seat } => write!(f, "seat {} is played here", seat.index()),
            Self::SeatsChanged { seat } => {
                write!(f, "seat {} conflicts with an earlier sender", seat.index())
            }
            Self::AckBeyondSent { ack, sent } => {
                write!(f, "ack {ack} is past the {sent} frames sent")
            }
            Self::Gap {
                seat,
                start,
                expected,
            } => write!(
                f,
                "seat {} run starts at {start}, first missing frame is {expected}",
                seat.index()
            ),
            Self::Contradiction { seat, frame } => write!(
                f,
                "seat {} input for frame {frame} contradicts the confirmed one",
                seat.index()
            ),
            Self::DigestOffGrid { frame } => write!(f, "digest frame {frame} is off the grid"),
            Self::DigestContradiction { frame } => {
                write!(f, "digest for frame {frame} contradicts an earlier one")
            }
        }
    }
}

impl core::error::Error for PacketError {}

/// What a save slot holds besides the caller's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SaveMeta {
    /// The frame whose starting state the slot holds.
    frame: Option<u64>,
    /// The digest after stepping that frame, for digest frames only.
    digest: Option<u64>,
}

/// A remote peer's digest for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RemoteDigest {
    entry: FrameDigest,
    compared: bool,
}

/// What this peer knows about one remote peer, held at its lowest seat.
#[derive(Clone, Copy, Debug)]
struct Link {
    /// Its seats, empty until it has been heard from.
    seats: PeerSet,
    /// Frames of local input it holds.
    acked: u64,
    sync: TimeSync,
}

impl Link {
    const fn new() -> Self {
        Self {
            seats: PeerSet::EMPTY,
            acked: 0,
            sync: TimeSync::new(),
        }
    }
}

/// A rollback session for one machine, saving states of type `S`.
#[derive(Clone, Debug)]
pub struct RollbackSession<S> {
    config: RollbackConfig,
    /// The next frame to step: frames `0..frame` have been stepped.
    frame: u64,
    /// The earliest frame stepped on a prediction that proved wrong.
    pending: Option<u64>,
    /// Per seat, how many frames of input are held contiguously from 0.
    known: [u64; SEATS],
    /// Per seat, a ring of [`INPUT_HISTORY`] frames of input.
    inputs: Vec<[u8; WIDTH]>,
    /// States saved before stepping each recent frame.
    saves: Vec<S>,
    save_meta: Vec<SaveMeta>,
    /// The next digest frame to confirm.
    next_digest: u64,
    local_digests: Vec<Option<FrameDigest>>,
    newest_digest: Option<FrameDigest>,
    /// Per remote peer (by lowest seat), a ring of its digests.
    remote_digests: Vec<Option<RemoteDigest>>,
    /// The peer (by lowest seat) that plays each remote seat, once heard.
    owner: [Option<PeerId>; SEATS],
    links: [Link; SEATS],
    desyncs: [Option<DesyncEvent>; DESYNC_QUEUE],
    desync_head: usize,
    desync_len: usize,
    stats: RollbackStats,
}

impl<S> RollbackSession<S> {
    /// A session at frame 0, with `max_prediction + 2` save slots each
    /// built once by `make_state`.
    ///
    /// # Errors
    ///
    /// [`RollbackConfigError`] when the configuration is out of range.
    pub fn new(
        config: RollbackConfig,
        mut make_state: impl FnMut() -> S,
    ) -> Result<Self, RollbackConfigError> {
        config.validate()?;
        let slots = usize::from(config.max_prediction).saturating_add(2);
        let mut known = [0u64; SEATS];
        for seat in config.local.iter() {
            if let Some(held) = known.get_mut(seat_index(seat)) {
                *held = u64::from(config.input_delay);
            }
        }
        Ok(Self {
            config,
            frame: 0,
            pending: None,
            known,
            inputs: vec![[0; WIDTH]; SEATS.saturating_mul(HISTORY)],
            saves: (0..slots).map(|_| make_state()).collect(),
            save_meta: vec![SaveMeta::default(); slots],
            next_digest: u64::from(config.digest_interval),
            local_digests: vec![None; DIGESTS],
            newest_digest: None,
            remote_digests: vec![None; SEATS.saturating_mul(DIGESTS)],
            owner: [None; SEATS],
            links: [Link::new(); SEATS],
            desyncs: [None; DESYNC_QUEUE],
            desync_head: 0,
            desync_len: 0,
            stats: RollbackStats::default(),
        })
    }

    /// The configuration the session was built with.
    #[must_use]
    pub const fn config(&self) -> &RollbackConfig {
        &self.config
    }

    /// The next frame to step; frames `0..frame()` have been stepped.
    #[must_use]
    pub const fn frame(&self) -> u64 {
        self.frame
    }

    /// Frames below this have every seat's real input.
    #[must_use]
    pub fn confirmed_frame(&self) -> u64 {
        self.min_known()
    }

    /// The frame the next local input will be played at.
    ///
    /// A scripted or replayed input must be derived from this, never from
    /// [`Self::frame`], so it does not depend on how the network behaved.
    #[must_use]
    pub const fn next_local_frame(&self) -> u64 {
        self.frame.saturating_add(self.config.input_delay as u64)
    }

    /// Whether a local seat still owes its input for this frame. Asked
    /// once per tick; false while a stalled frame waits with its input in.
    #[must_use]
    pub fn wants_local_input(&self) -> bool {
        let due = self.next_local_frame();
        self.config
            .local
            .iter()
            .any(|seat| self.known_of(seat) <= due)
    }

    /// Counters since construction.
    #[must_use]
    pub const fn stats(&self) -> RollbackStats {
        self.stats
    }

    /// Submits one local seat's input, returning the frame it will be
    /// played at.
    ///
    /// # Errors
    ///
    /// [`RollbackError::NotLocal`], [`RollbackError::WrongWidth`], or
    /// [`RollbackError::AlreadySubmitted`] when the seat's input for this
    /// frame is already in (as it is while `advance` stalls).
    pub fn add_local_input(&mut self, seat: PeerId, input: &[u8]) -> Result<u64, RollbackError> {
        if !self.config.local.contains(seat) {
            return Err(RollbackError::NotLocal { seat });
        }
        if input.len() != usize::from(self.config.input_bytes) {
            return Err(RollbackError::WrongWidth {
                found: input.len(),
                expected: self.config.input_bytes,
            });
        }
        let frame = self.next_local_frame();
        if self.known_of(seat) > frame {
            return Err(RollbackError::AlreadySubmitted { seat, frame });
        }
        self.store_input(seat, frame, widen(input));
        Ok(frame)
    }

    /// Rolls back if a correction arrived, then steps one frame unless
    /// the session must stall.
    ///
    /// # Errors
    ///
    /// [`RollbackError::MissingLocalInput`] when a local seat has not
    /// submitted for this frame; nothing is stepped or rolled back.
    /// [`RollbackError::StateUnavailable`] if the saved state a rollback
    /// needs is gone, which the prediction window rules out.
    pub fn advance<G>(&mut self, game: &mut G) -> Result<AdvanceReport, RollbackError>
    where
        G: RollbackGame<Saved = S>,
    {
        let due = self.next_local_frame();
        if let Some(seat) = self
            .config
            .local
            .iter()
            .find(|seat| self.known_of(*seat) <= due)
        {
            return Err(RollbackError::MissingLocalInput { seat, frame: due });
        }
        let rollback_depth = self.resolve_rollback(game)?;
        self.confirm_digests();
        if let Some(stall) = self.stall() {
            self.stats.stalls = self.stats.stalls.saturating_add(1);
            return Ok(AdvanceReport {
                frame: self.frame,
                stall: Some(stall),
                rollback_depth,
                predicted: false,
            });
        }
        let predicted = self.step(game);
        self.stats.frames_advanced = self.stats.frames_advanced.saturating_add(1);
        if predicted {
            self.stats.predicted_frames = self.stats.predicted_frames.saturating_add(1);
        }
        self.confirm_digests();
        Ok(AdvanceReport {
            frame: self.frame,
            stall: None,
            rollback_depth,
            predicted,
        })
    }

    /// Writes the next datagram for the remote peer playing `to` into
    /// `out`, returning its length.
    ///
    /// The run holds every local input frame that peer has not
    /// acknowledged, oldest first, as many as fit in `out` (capped at
    /// [`MAX_PACKET_BYTES`]); unacknowledged frames are resent in every
    /// datagram, so a lost one costs no round trip. Send one per tick to
    /// each remote peer, addressed by any seat it plays.
    ///
    /// # Errors
    ///
    /// [`RollbackError::NotRemote`] when `to` is not a remote seat, and
    /// [`RollbackError::Encode`] when `out` cannot hold the header.
    pub fn next_packet(&mut self, to: PeerId, out: &mut [u8]) -> Result<usize, RollbackError> {
        if !self.config.remote().contains(to) {
            return Err(RollbackError::NotRemote { seat: to });
        }
        let link = self.link(self.peer_of(to));
        let seats = if link.seats.is_empty() {
            PeerSet::EMPTY.with(to)
        } else {
            link.seats
        };
        let ack = seats
            .iter()
            .map(|seat| self.known_of(seat))
            .min()
            .unwrap_or(0);
        let sendable = self.local_known();
        let start = link.acked.min(sendable);
        let width = usize::from(self.config.input_bytes);
        let local = self.config.local;
        let digest = self.newest_digest;
        let fixed = if digest.is_some() {
            INPUT_PACKET_HEADER_BYTES.saturating_add(DIGEST_ENTRY_BYTES)
        } else {
            INPUT_PACKET_HEADER_BYTES
        };
        let per_frame = usize::try_from(local.count())
            .unwrap_or(usize::MAX)
            .saturating_mul(width);
        let room = out.len().min(MAX_PACKET_BYTES).saturating_sub(fixed);
        let fit = u64::try_from(room.checked_div(per_frame).unwrap_or(0)).unwrap_or(0);
        let ceiling = u64::from(max_run_frames(
            local.count(),
            self.config.input_bytes,
            digest.is_some(),
        ));
        let count = sendable.saturating_sub(start).min(fit).min(ceiling);
        let header = Header {
            seats: local,
            input_bytes: self.config.input_bytes,
            session: self.config.session,
            frame: self.frame,
            ack,
            start,
            count: u16::try_from(count).unwrap_or(0),
            advantage: link.sync.reported(),
            digest,
        };
        let mut writer = ByteWriter::new(out);
        header.write(&mut writer).map_err(RollbackError::Encode)?;
        for frame in start..start.saturating_add(count) {
            for seat in local.iter() {
                let stored = self.stored_input(seat, frame);
                let bytes = stored.get(..width).unwrap_or(&[]);
                writer.put_bytes(bytes).map_err(RollbackError::Encode)?;
            }
        }
        self.stats.packets_sent = self.stats.packets_sent.saturating_add(1);
        Ok(writer.position())
    }

    /// Absorbs one datagram: acknowledgements, timing, remote inputs and
    /// a digest. Duplicated, reordered and stale datagrams are accepted
    /// and change nothing they should not.
    ///
    /// # Errors
    ///
    /// A [`PacketError`] for a malformed or hostile datagram. A refused
    /// datagram leaves the session exactly as it was.
    pub fn receive_packet(&mut self, bytes: &[u8]) -> Result<(), PacketError> {
        let outcome = read_packet(bytes)
            .map_err(PacketError::Decode)
            .and_then(|packet| {
                self.check_packet(&packet)?;
                self.apply_packet(&packet);
                Ok(())
            });
        if outcome.is_ok() {
            self.stats.packets_received = self.stats.packets_received.saturating_add(1);
        } else {
            self.stats.packets_refused = self.stats.packets_refused.saturating_add(1);
        }
        outcome
    }

    /// This peer's estimated lead over the remote peer playing `seat`, in
    /// frames: positive when this peer runs ahead. `None` for a seat that
    /// is not remote or before enough datagrams have arrived.
    #[must_use]
    pub fn frame_advantage(&self, seat: PeerId) -> Option<i32> {
        if !self.config.remote().contains(seat) {
            return None;
        }
        self.link(self.peer_of(seat)).sync.lead()
    }

    /// Frames this peer should skip so the slowest remote peer can catch
    /// up: the largest lead over any remote peer, zero when no lead
    /// exceeds one frame, at most [`MAX_RECOMMENDED_WAIT`].
    #[must_use]
    pub fn recommended_wait_frames(&self) -> u32 {
        let lead = self
            .config
            .remote()
            .iter()
            .filter_map(|seat| self.frame_advantage(seat))
            .max()
            .unwrap_or(0);
        if lead <= 1 {
            0
        } else {
            u32::try_from(lead).unwrap_or(0).min(MAX_RECOMMENDED_WAIT)
        }
    }

    /// This peer's confirmed digest at `frame`, while it is still held.
    #[must_use]
    pub fn confirmed_digest(&self, frame: u64) -> Option<u64> {
        self.local_digest(frame)
    }

    /// The newest confirmed digest, which every datagram carries.
    #[must_use]
    pub const fn last_confirmed_digest(&self) -> Option<FrameDigest> {
        self.newest_digest
    }

    /// Takes the oldest desync event not yet taken.
    pub fn poll_desync(&mut self) -> Option<DesyncEvent> {
        if self.desync_len == 0 {
            return None;
        }
        let event = self.desyncs.get_mut(self.desync_head)?.take();
        self.desync_head = next_ring_index(self.desync_head, DESYNC_QUEUE);
        self.desync_len = self.desync_len.saturating_sub(1);
        event
    }

    /// A digest of every part of the session that can affect what it
    /// does next, folded in seat and slot order. Counters, queued desync
    /// events and the caller's saved states are not part of it.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        let config = &self.config;
        digest.write_u8(config.players);
        digest.write_u8(config.local.bits());
        digest.write_u8(config.input_bytes);
        digest.write_u8(config.input_delay);
        digest.write_u8(config.max_prediction);
        digest.write_u16(config.digest_interval);
        digest.write_u64(config.session);
        digest.write_u64(self.frame);
        fold_option(&mut digest, self.pending);
        let width = usize::from(config.input_bytes);
        for seat in config.roster().iter() {
            let known = self.known_of(seat);
            digest.write_u64(known);
            for frame in known.saturating_sub(INPUT_HISTORY)..known {
                digest.write_bytes(self.stored_input(seat, frame).get(..width).unwrap_or(&[]));
            }
            digest.write_u8(self.owner_of(seat).map_or(u8::MAX, PeerId::index));
            let link = self.link(seat);
            digest.write_u8(link.seats.bits());
            digest.write_u64(link.acked);
            link.sync.fold(&mut digest);
        }
        for meta in &self.save_meta {
            fold_option(&mut digest, meta.frame);
            fold_option(&mut digest, meta.digest);
        }
        digest.write_u64(self.next_digest);
        for entry in &self.local_digests {
            fold_entry(&mut digest, *entry);
        }
        for remote in &self.remote_digests {
            fold_entry(&mut digest, remote.map(|held| held.entry));
            digest.write_bool(remote.is_some_and(|held| held.compared));
        }
        digest.finish()
    }

    // ---- inputs ----------------------------------------------------

    fn known_of(&self, seat: PeerId) -> u64 {
        self.known.get(seat_index(seat)).copied().unwrap_or(0)
    }

    /// The fewest frames any seat holds: frames below it are confirmed.
    fn min_known(&self) -> u64 {
        self.config
            .roster()
            .iter()
            .map(|seat| self.known_of(seat))
            .min()
            .unwrap_or(self.frame)
    }

    /// Frames of input every local seat holds, which is what can be sent.
    fn local_known(&self) -> u64 {
        self.config
            .local
            .iter()
            .map(|seat| self.known_of(seat))
            .min()
            .unwrap_or(0)
    }

    fn input_index(seat: PeerId, frame: u64) -> usize {
        seat_index(seat)
            .saturating_mul(HISTORY)
            .saturating_add(history_slot(frame))
    }

    fn stored_input(&self, seat: PeerId, frame: u64) -> [u8; WIDTH] {
        self.inputs
            .get(Self::input_index(seat, frame))
            .copied()
            .unwrap_or([0; WIDTH])
    }

    /// The seat's newest confirmed input, which is also its prediction.
    fn last_input(&self, seat: PeerId) -> [u8; WIDTH] {
        self.known_of(seat)
            .checked_sub(1)
            .map_or([0; WIDTH], |frame| self.stored_input(seat, frame))
    }

    /// Stores the seat's input for `frame`, which must be the first frame
    /// it is missing.
    fn store_input(&mut self, seat: PeerId, frame: u64, input: [u8; WIDTH]) {
        if let Some(slot) = self.inputs.get_mut(Self::input_index(seat, frame)) {
            *slot = input;
        }
        if let Some(held) = self.known.get_mut(seat_index(seat)) {
            *held = frame.saturating_add(1);
        }
    }

    fn frame_inputs(&self, frame: u64) -> FrameInputs {
        let mut inputs = FrameInputs {
            players: self.config.players,
            input_bytes: self.config.input_bytes,
            confirmed: PeerSet::EMPTY,
            bytes: [[0; WIDTH]; SEATS],
        };
        for seat in self.config.roster().iter() {
            let value = if frame < self.known_of(seat) {
                inputs.confirmed = inputs.confirmed.with(seat);
                self.stored_input(seat, frame)
            } else {
                self.last_input(seat)
            };
            if let Some(slot) = inputs.bytes.get_mut(seat_index(seat)) {
                *slot = value;
            }
        }
        inputs
    }

    // ---- stepping --------------------------------------------------

    fn save_slot(&self, frame: u64) -> usize {
        let slots = u64::try_from(self.saves.len()).unwrap_or(1);
        usize::try_from(frame.checked_rem(slots).unwrap_or(0)).unwrap_or(0)
    }

    fn is_digest_frame(&self, frame: u64) -> bool {
        frame > 0 && frame.checked_rem(u64::from(self.config.digest_interval)) == Some(0)
    }

    /// Saves the state before the current frame, steps it, and records
    /// its digest when one is due. Returns whether any input was
    /// predicted.
    fn step<G: RollbackGame<Saved = S>>(&mut self, game: &mut G) -> bool {
        let frame = self.frame;
        let slot = self.save_slot(frame);
        if let Some(saved) = self.saves.get_mut(slot) {
            game.save(saved);
        }
        let inputs = self.frame_inputs(frame);
        game.step(frame, &inputs);
        self.frame = frame.saturating_add(1);
        let digest = self.is_digest_frame(self.frame).then(|| game.digest());
        if let Some(meta) = self.save_meta.get_mut(slot) {
            *meta = SaveMeta {
                frame: Some(frame),
                digest,
            };
        }
        !inputs.all_confirmed()
    }

    /// Loads the state before the earliest mispredicted frame and steps
    /// back up to the current frame. Returns the depth.
    fn resolve_rollback<G: RollbackGame<Saved = S>>(
        &mut self,
        game: &mut G,
    ) -> Result<u64, RollbackError> {
        let Some(target) = self.pending else {
            return Ok(0);
        };
        let slot = self.save_slot(target);
        let held = self.save_meta.get(slot).and_then(|meta| meta.frame);
        let saved = self.saves.get(slot).filter(|_| held == Some(target));
        let Some(saved) = saved else {
            return Err(RollbackError::StateUnavailable { frame: target });
        };
        game.load(saved);
        self.pending = None;
        let end = self.frame;
        self.frame = target;
        while self.frame < end {
            self.step(game);
        }
        let depth = end.saturating_sub(target);
        let stats = &mut self.stats;
        stats.rollbacks = stats.rollbacks.saturating_add(1);
        stats.resimulated_frames = stats.resimulated_frames.saturating_add(depth);
        stats.max_rollback_depth = stats.max_rollback_depth.max(depth);
        Ok(depth)
    }

    fn stall(&self) -> Option<Stall> {
        let confirmed = self.min_known();
        let window = confirmed.saturating_add(u64::from(self.config.max_prediction));
        if self.frame >= window {
            return Some(Stall::PredictionWindow { confirmed });
        }
        let acked = self
            .config
            .remote()
            .iter()
            .map(|seat| self.link(self.peer_of(seat)).acked)
            .min()?;
        let next_input = self
            .frame
            .saturating_add(1)
            .saturating_add(u64::from(self.config.input_delay));
        (next_input >= acked.saturating_add(INPUT_HISTORY))
            .then_some(Stall::Unacknowledged { acked })
    }

    // ---- peers -----------------------------------------------------

    fn owner_of(&self, seat: PeerId) -> Option<PeerId> {
        self.owner.get(seat_index(seat)).copied().flatten()
    }

    /// The seat a remote seat's peer is filed under: its owner once
    /// heard from, the seat itself before.
    fn peer_of(&self, seat: PeerId) -> PeerId {
        self.owner_of(seat).unwrap_or(seat)
    }

    fn link(&self, peer: PeerId) -> Link {
        self.links
            .get(seat_index(peer))
            .copied()
            .unwrap_or(Link::new())
    }

    // ---- receiving -------------------------------------------------

    /// Every refusal, decided before anything changes.
    fn check_packet(&self, packet: &Packet<'_>) -> Result<(), PacketError> {
        let config = &self.config;
        if packet.session() != config.session {
            return Err(PacketError::WrongSession {
                expected: config.session,
                found: packet.session(),
            });
        }
        if packet.input_bytes() != config.input_bytes {
            return Err(PacketError::WrongWidth {
                expected: config.input_bytes,
                found: packet.input_bytes(),
            });
        }
        let seats = packet.seats();
        if let Some(seat) = seats.without_all(config.roster()).iter().next() {
            return Err(PacketError::UnknownSeat { seat });
        }
        if let Some(seat) = seats.iter().find(|seat| config.local.contains(*seat)) {
            return Err(PacketError::NotRemote { seat });
        }
        let sender = packet.sender();
        if let Some(seat) = seats
            .iter()
            .find(|seat| self.owner_of(*seat).is_some_and(|owner| owner != sender))
        {
            return Err(PacketError::SeatsChanged { seat });
        }
        let known_seats = self.link(sender).seats;
        if !known_seats.is_empty() && known_seats != seats {
            return Err(PacketError::SeatsChanged { seat: sender });
        }
        let sent = self.local_known();
        if packet.ack() > sent {
            return Err(PacketError::AckBeyondSent {
                ack: packet.ack(),
                sent,
            });
        }
        self.check_run(packet)?;
        self.check_digest(packet)
    }

    fn check_run(&self, packet: &Packet<'_>) -> Result<(), PacketError> {
        if packet.count() == 0 {
            return Ok(());
        }
        for seat in packet.seats().iter() {
            let expected = self.known_of(seat);
            if packet.start() > expected {
                return Err(PacketError::Gap {
                    seat,
                    start: packet.start(),
                    expected,
                });
            }
            let held_from = expected.saturating_sub(INPUT_HISTORY).max(packet.start());
            let held_to = expected.min(packet.start().saturating_add(packet.count().into()));
            for frame in held_from..held_to {
                let carried = packet.input(frame, seat).map(widen);
                if carried != Some(self.stored_input(seat, frame)) {
                    return Err(PacketError::Contradiction { seat, frame });
                }
            }
        }
        Ok(())
    }

    fn check_digest(&self, packet: &Packet<'_>) -> Result<(), PacketError> {
        let Some(entry) = packet.digest() else {
            return Ok(());
        };
        if !self.is_digest_frame(entry.frame) {
            return Err(PacketError::DigestOffGrid { frame: entry.frame });
        }
        let held = self
            .remote_digest_index(packet.sender(), entry.frame)
            .and_then(|index| self.remote_digests.get(index).copied().flatten());
        if held.is_some_and(|held| held.entry.frame == entry.frame && held.entry != entry) {
            return Err(PacketError::DigestContradiction { frame: entry.frame });
        }
        Ok(())
    }

    fn apply_packet(&mut self, packet: &Packet<'_>) {
        let sender = packet.sender();
        let seats = packet.seats();
        for seat in seats.iter() {
            if let Some(owner) = self.owner.get_mut(seat_index(seat)) {
                *owner = Some(sender);
            }
        }
        let frame = self.frame;
        if let Some(link) = self.links.get_mut(seat_index(sender)) {
            link.seats = seats;
            link.acked = link.acked.max(packet.ack());
            link.sync.observe(frame, packet.frame(), packet.advantage());
        }
        self.absorb_run(packet);
        if let Some(entry) = packet.digest() {
            self.absorb_digest(sender, entry);
        }
    }

    fn absorb_run(&mut self, packet: &Packet<'_>) {
        let width = usize::from(packet.input_bytes());
        let seats = packet.seats();
        let per_frame = usize::try_from(seats.count())
            .unwrap_or(0)
            .saturating_mul(width);
        if per_frame == 0 {
            return;
        }
        // A frame at or past this would overwrite one a resimulation may
        // still read.
        let limit = self.min_known().saturating_add(INPUT_HISTORY);
        let mut frame = packet.start();
        for frame_bytes in packet.run().chunks_exact(per_frame) {
            for (seat, bytes) in seats.iter().zip(frame_bytes.chunks_exact(width)) {
                self.absorb_input(seat, frame, widen(bytes), limit);
            }
            frame = frame.saturating_add(1);
        }
    }

    fn absorb_input(&mut self, seat: PeerId, frame: u64, input: [u8; WIDTH], limit: u64) {
        if frame != self.known_of(seat) {
            return;
        }
        if frame >= limit {
            self.stats.frames_beyond_window = self.stats.frames_beyond_window.saturating_add(1);
            return;
        }
        // Every predicted frame of this seat used its last confirmed
        // input, so one comparison finds a misprediction. Frames at or
        // after a pending rollback target are resimulated anyway.
        let simulated = frame < self.frame && self.pending.is_none_or(|target| frame < target);
        if simulated && input != self.last_input(seat) {
            self.pending = Some(frame);
        }
        self.store_input(seat, frame, input);
    }

    // ---- digests ---------------------------------------------------

    fn digest_index(&self, frame: u64) -> Option<u64> {
        frame.checked_div(u64::from(self.config.digest_interval))
    }

    fn remote_digest_index(&self, peer: PeerId, frame: u64) -> Option<usize> {
        let slot = digest_ring_slot(self.digest_index(frame)?);
        Some(
            seat_index(peer)
                .saturating_mul(DIGESTS)
                .saturating_add(slot),
        )
    }

    fn local_digest(&self, frame: u64) -> Option<u64> {
        let slot = digest_ring_slot(self.digest_index(frame)?);
        self.local_digests
            .get(slot)
            .copied()
            .flatten()
            .filter(|entry| entry.frame == frame)
            .map(|entry| entry.digest)
    }

    /// Records every digest frame whose inputs are now all confirmed.
    /// Called only when no rollback is pending, so the digest held for
    /// such a frame came from stepping it with the inputs that stand.
    fn confirm_digests(&mut self) {
        let ready = self.min_known().min(self.frame);
        while self.next_digest <= ready {
            let frame = self.next_digest;
            let stepped = frame.saturating_sub(1);
            let meta = self.save_meta.get(self.save_slot(stepped)).copied();
            if let Some(digest) = meta
                .filter(|meta| meta.frame == Some(stepped))
                .and_then(|meta| meta.digest)
            {
                self.record_local_digest(FrameDigest { frame, digest });
            }
            self.next_digest = frame.saturating_add(u64::from(self.config.digest_interval));
        }
    }

    fn record_local_digest(&mut self, entry: FrameDigest) {
        if let Some(index) = self.digest_index(entry.frame)
            && let Some(slot) = self.local_digests.get_mut(digest_ring_slot(index))
        {
            *slot = Some(entry);
        }
        self.newest_digest = Some(entry);
        for peer in self.config.remote().iter() {
            let Some(index) = self.remote_digest_index(peer, entry.frame) else {
                continue;
            };
            let Some(Some(held)) = self.remote_digests.get(index).copied() else {
                continue;
            };
            if held.entry.frame == entry.frame && !held.compared {
                if let Some(Some(stored)) = self.remote_digests.get_mut(index) {
                    stored.compared = true;
                }
                self.compare_digests(peer, entry.frame, entry.digest, held.entry.digest);
            }
        }
    }

    fn absorb_digest(&mut self, peer: PeerId, entry: FrameDigest) {
        let Some(index) = self.remote_digest_index(peer, entry.frame) else {
            return;
        };
        let held = self.remote_digests.get(index).copied().flatten();
        if held.is_some_and(|held| held.entry.frame >= entry.frame) {
            // The same digest again, or an older one arriving late.
            return;
        }
        let local = self.local_digest(entry.frame);
        if let Some(slot) = self.remote_digests.get_mut(index) {
            *slot = Some(RemoteDigest {
                entry,
                compared: local.is_some(),
            });
        }
        if let Some(local) = local {
            self.compare_digests(peer, entry.frame, local, entry.digest);
        }
    }

    fn compare_digests(&mut self, peer: PeerId, frame: u64, local: u64, remote: u64) {
        self.stats.digests_compared = self.stats.digests_compared.saturating_add(1);
        if local == remote {
            return;
        }
        self.stats.desyncs = self.stats.desyncs.saturating_add(1);
        if self.desync_len >= DESYNC_QUEUE {
            self.stats.desyncs_dropped = self.stats.desyncs_dropped.saturating_add(1);
            return;
        }
        let tail = self.desync_head.saturating_add(self.desync_len);
        let tail = tail.checked_rem(DESYNC_QUEUE).unwrap_or(0);
        if let Some(slot) = self.desyncs.get_mut(tail) {
            *slot = Some(DesyncEvent {
                frame,
                local,
                remote,
                peer,
            });
            self.desync_len = self.desync_len.saturating_add(1);
        }
    }
}

fn next_ring_index(index: usize, len: usize) -> usize {
    let next = index.saturating_add(1);
    if next >= len { 0 } else { next }
}

fn fold_option(digest: &mut Digest, value: Option<u64>) {
    match value {
        Some(value) => {
            digest.write_bool(true);
            digest.write_u64(value);
        }
        None => digest.write_bool(false),
    }
}

fn fold_entry(digest: &mut Digest, entry: Option<FrameDigest>) {
    match entry {
        Some(entry) => {
            digest.write_bool(true);
            digest.write_u64(entry.frame);
            digest.write_u64(entry.digest);
        }
        None => digest.write_bool(false),
    }
}
