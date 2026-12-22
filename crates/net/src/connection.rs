//! Client and server connections: a handshake that resists address
//! spoofing, version and layout checks, timeouts, keepalives, and clean
//! or abrupt disconnects, with a [`Transport`] per connection.
//!
//! Neither side owns a socket or reads a clock. The caller passes every
//! received datagram with the address it came from, asks for datagrams to
//! send (each with the address it goes to), and supplies the time in
//! microseconds.
//!
//! # The handshake
//!
//! 1. The client sends a **request**: protocol id, version, transport
//!    layout digest, and a random nonce the caller chose, padded to
//!    [`HANDSHAKE_BYTES`].
//! 2. The server keeps **no state**. It checks the protocol (a foreign
//!    protocol is ignored silently), the version and the layout (a
//!    mismatch is answered with a denial naming the server's version),
//!    and answers with a **challenge**: the nonce, the time it was issued,
//!    and a token, SipHash-2-4 under the server's secret over the
//!    client's address, nonce, protocol and issue time.
//! 3. The client echoes the token in a **response**, padded like the
//!    request, with an optional connect payload (a ticket or credential
//!    for the application) inside the padding. Only a client that can
//!    receive at the address it claims can do this, so a spoofed source
//!    never reaches step 4.
//! 4. The server recomputes the token and checks its age. If the server
//!    requires approval, the application sees the payload and approves or
//!    rejects it; only then is a client slot claimed and **accept** sent,
//!    with a session key derived from the same inputs. A lost accept is
//!    answered again when the response is repeated. A copy of a response
//!    whose connection has since closed is refused, for as long as its
//!    token would be valid.
//!
//! Every server reply is smaller than the request that caused it, and
//! each request causes at most one reply, so the server cannot be used to
//! amplify traffic toward a forged address.
//!
//! After the handshake every datagram carries the 64-bit session key; a
//! datagram from the right address with the wrong key is refused. The key
//! is not secret from anything on the path: this is protection against
//! off-path spoofing, not encryption or authentication of content.
//!
//! # Wire format
//!
//! The first byte is a tag; integers are little-endian.
//!
//! | tag | packet | body |
//! |---|---|---|
//! | `0xC1` | request | protocol `u64`, version `u32`, layout `u64`, nonce `u64`, zeros to 256 bytes |
//! | `0xC2` | challenge | nonce `u64`, issued `u64`, token `u64` |
//! | `0xC3` | response | protocol, version, layout, nonce, issued, token, payload length `u16`, connect payload, zeros to 256 bytes |
//! | `0xC4` | accept | nonce `u64`, session key `u64`, client index `u16` |
//! | `0xC5` | deny | nonce `u64`, reason `u8`, detail `u32` (server version for a version mismatch, the application's code for a rejection, else zero) |
//! | `0xC6` | data | session key `u64`, then one transport packet |
//! | `0xC7` | disconnect | session key `u64`, code `u8` |

use core::fmt;
use std::collections::VecDeque;

use crate::Endpoint;
use crate::codec::{ByteReader, ByteWriter, DecodeError, DecodeErrorKind, EncodeError, siphash24};
use crate::transport::{
    Delivered, SendError, Transport, TransportConfig, TransportConfigError, TransportStats,
};

/// The padded size of a request and of a response, in bytes. Larger than
/// any reply, which is what makes the server useless as an amplifier.
pub const HANDSHAKE_BYTES: usize = 256;

/// Bytes a data packet adds in front of its transport packet.
pub const DATA_PREFIX_BYTES: usize = 9;

/// The largest server reply to a handshake packet.
const REPLY_BYTES: usize = 25;

/// Replies the server holds before it starts dropping new ones.
const MAX_PENDING_REPLIES: usize = 256;

const TAG_REQUEST: u8 = 0xC1;
const TAG_CHALLENGE: u8 = 0xC2;
const TAG_RESPONSE: u8 = 0xC3;
const TAG_ACCEPT: u8 = 0xC4;
const TAG_DENY: u8 = 0xC5;
const TAG_DATA: u8 = 0xC6;
const TAG_DISCONNECT: u8 = 0xC7;

const CHALLENGE_BYTES: usize = 25;
const ACCEPT_BYTES: usize = 19;
const DENY_BYTES: usize = 14;

const _: () = assert!(
    CHALLENGE_BYTES <= REPLY_BYTES && ACCEPT_BYTES <= REPLY_BYTES && DENY_BYTES <= REPLY_BYTES,
    "every handshake reply must fit the reply buffer"
);
const _: () = assert!(
    DATA_PREFIX_BYTES + crate::transport::DEFAULT_PACKET_BYTES <= crate::MTU_FLOOR,
    "a data datagram built on the default transport must fit the smallest assumed path"
);
const _: () = assert!(
    REPLY_BYTES < HANDSHAKE_BYTES,
    "a reply must be smaller than the request that causes it, or the server amplifies"
);

const DENY_VERSION: u8 = 1;
const DENY_LAYOUT: u8 = 2;
const DENY_FULL: u8 = 3;
const DENY_EXPIRED: u8 = 4;
const DENY_REJECTED: u8 = 5;

/// Bytes of a response before its connect payload: tag, protocol,
/// version, layout, nonce, issue time, token and the payload's length.
const RESPONSE_FIXED_BYTES: usize = 47;

/// The longest connect payload a client may send with its response: an
/// opaque ticket or credential the server's application checks before the
/// client is given a slot. It rides in the response's padding, so the
/// amplification bound is unchanged.
pub const MAX_CONNECT_PAYLOAD: usize = HANDSHAKE_BYTES - RESPONSE_FIXED_BYTES;

/// Why the server refused a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// The client speaks another version.
    VersionMismatch {
        /// The server's version.
        server_version: u32,
    },
    /// The client's channel layout or fragment size differs.
    LayoutMismatch,
    /// Every client slot is taken.
    ServerFull,
    /// The server's application refused the connect payload, with this
    /// code.
    Rejected {
        /// The application's code.
        code: u8,
    },
}

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    /// This side closed it, with this code.
    Local(u8),
    /// The other side said goodbye, with this code.
    Remote(u8),
    /// Nothing arrived for longer than the timeout.
    TimedOut,
    /// The same address connected again with a new nonce: the client
    /// restarted, and the old connection was dropped.
    Replaced,
    /// The server refused the handshake.
    Denied(DenyReason),
    /// The handshake did not finish in time.
    HandshakeTimedOut,
}

/// Why a received datagram was refused. Refusals change nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionError {
    /// The datagram is malformed.
    Decode(DecodeError),
    /// The datagram belongs to another protocol; ignored without a reply.
    WrongProtocol {
        /// The protocol id it named.
        found: u64,
    },
    /// A response's token was not minted by this server for this address.
    InvalidToken,
    /// A response's token is older than the challenge lifetime; a denial
    /// was queued so the client starts over.
    ExpiredToken,
    /// Data or a disconnect from an address with no connection.
    UnknownSender,
    /// Data or a disconnect with the wrong session key.
    WrongSessionKey,
    /// A packet this side never receives, or one that does not fit the
    /// current state.
    Unexpected {
        /// Its tag.
        tag: u8,
    },
    /// A client received a datagram from somewhere other than its server.
    NotFromServer,
    /// A response for a connection that has already closed: a late copy
    /// or a replay, which must not bring the connection back.
    Replayed,
}

impl From<DecodeError> for ConnectionError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "malformed datagram: {error}"),
            Self::WrongProtocol { found } => write!(f, "foreign protocol {found:#x}"),
            Self::InvalidToken => f.write_str("challenge token is not valid for this address"),
            Self::ExpiredToken => f.write_str("challenge token has expired"),
            Self::UnknownSender => f.write_str("no connection from this address"),
            Self::WrongSessionKey => f.write_str("session key does not match the connection"),
            Self::Unexpected { tag } => write!(f, "unexpected packet {tag:#x}"),
            Self::NotFromServer => f.write_str("datagram did not come from the server"),
            Self::Replayed => f.write_str("response for a connection that has already closed"),
        }
    }
}

impl core::error::Error for ConnectionError {}

/// Why a send through a connection was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionSendError {
    /// No live connection: the client id is stale, or the client is not
    /// connected.
    NotConnected,
    /// The transport refused the message.
    Send(SendError),
}

impl fmt::Display for ConnectionSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => f.write_str("not connected"),
            Self::Send(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for ConnectionSendError {}

/// A server's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    /// Identifies the application; datagrams naming another are ignored.
    pub protocol_id: u64,
    /// The protocol version; clients must match it exactly.
    pub version: u32,
    /// The most simultaneous clients.
    pub max_clients: u16,
    /// The key challenge tokens and session keys are minted under. Fill it
    /// from a cryptographically secure source; anyone who knows it can
    /// forge tokens.
    pub secret: [u8; 16],
    /// How long a challenge token stays valid, in microseconds.
    pub challenge_lifetime_us: u64,
    /// A client silent for longer than this is dropped, in microseconds.
    pub timeout_us: u64,
    /// How many disconnect packets a closing connection sends.
    pub disconnect_repeats: u8,
    /// When set, a client that completes the handshake does not get a
    /// slot until the application approves its connect payload: the
    /// server reports [`ServerEvent::ApprovalRequested`] and waits for
    /// [`Server::approve`] or [`Server::reject`]. Without it, any host that
    /// can receive at the address it claims gets a slot.
    pub require_approval: bool,
    /// The transport every connection uses.
    pub transport: TransportConfig,
}

impl ServerConfig {
    /// A configuration with 64 clients, ten-second challenges, a
    /// ten-second timeout and four disconnect packets.
    #[must_use]
    pub const fn new(
        protocol_id: u64,
        version: u32,
        secret: [u8; 16],
        transport: TransportConfig,
    ) -> Self {
        Self {
            protocol_id,
            version,
            max_clients: 64,
            secret,
            challenge_lifetime_us: 10_000_000,
            timeout_us: 10_000_000,
            disconnect_repeats: 4,
            require_approval: false,
            transport,
        }
    }
}

/// A client's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientConfig {
    /// Must equal the server's.
    pub protocol_id: u64,
    /// Must equal the server's.
    pub version: u32,
    /// How often a handshake packet is repeated until answered, in
    /// microseconds.
    pub handshake_resend_us: u64,
    /// How long the whole handshake may take, in microseconds.
    pub handshake_timeout_us: u64,
    /// A server silent for longer than this ends the connection, in
    /// microseconds.
    pub timeout_us: u64,
    /// How many disconnect packets closing sends.
    pub disconnect_repeats: u8,
    /// Opaque bytes sent with the response, at most
    /// [`MAX_CONNECT_PAYLOAD`]: a ticket or credential for a server that
    /// requires approval.
    pub connect_payload: Vec<u8>,
    /// The transport, whose layout must match the server's.
    pub transport: TransportConfig,
}

impl ClientConfig {
    /// A configuration that repeats handshake packets every 100 ms, gives
    /// up on the handshake after five seconds, times out after ten, and
    /// sends four disconnect packets.
    #[must_use]
    pub const fn new(protocol_id: u64, version: u32, transport: TransportConfig) -> Self {
        Self {
            protocol_id,
            version,
            handshake_resend_us: 100_000,
            handshake_timeout_us: 5_000_000,
            timeout_us: 10_000_000,
            disconnect_repeats: 4,
            connect_payload: Vec::new(),
            transport,
        }
    }
}

/// Why a [`Client`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientConfigError {
    /// The transport configuration cannot work.
    Transport(TransportConfigError),
    /// The connect payload is longer than [`MAX_CONNECT_PAYLOAD`].
    PayloadTooLarge {
        /// Its length.
        len: usize,
    },
}

impl fmt::Display for ClientConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::PayloadTooLarge { len } => write!(
                f,
                "{len}-byte connect payload exceeds the {MAX_CONNECT_PAYLOAD}-byte ceiling"
            ),
        }
    }
}

impl core::error::Error for ClientConfigError {}

/// A handshake waiting for the application's approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId {
    index: u16,
    generation: u32,
}

/// Why [`Server::approve`] could not admit a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalError {
    /// No such request is waiting: it was already answered, or it expired.
    UnknownRequest,
    /// Every slot is taken; the client was told the server is full.
    ServerFull,
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownRequest => f.write_str("no such connection request is waiting"),
            Self::ServerFull => f.write_str("every client slot is taken"),
        }
    }
}

impl core::error::Error for ApprovalError {}

/// A connected client, as the server names it. Stale once that client
/// disconnects, even if its slot is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId {
    index: u16,
    generation: u32,
}

impl ClientId {
    /// The slot index, below [`ServerConfig::max_clients`].
    #[must_use]
    pub const fn index(self) -> u16 {
        self.index
    }
}

/// Something that happened on a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    /// A client finished the handshake.
    Connected {
        /// Its id.
        client: ClientId,
        /// Where it connected from.
        address: Endpoint,
    },
    /// A client finished the handshake on a server that requires
    /// approval: read its payload with [`Server::connect_payload`], then
    /// call [`Server::approve`] or [`Server::reject`]. Unanswered requests
    /// expire after the challenge lifetime.
    ApprovalRequested {
        /// The request.
        request: RequestId,
        /// Where it came from.
        address: Endpoint,
    },
    /// A client's connection ended; its id is now stale.
    Disconnected {
        /// Its id.
        client: ClientId,
        /// Where it was.
        address: Endpoint,
        /// Why.
        reason: DisconnectReason,
    },
}

/// A datagram the server wants sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// Where to send it.
    pub to: Endpoint,
    /// Its length at the start of the caller's buffer.
    pub len: usize,
}

/// Counters a server keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Handshake datagrams received (requests and responses).
    pub handshake_bytes_in: u64,
    /// Handshake replies sent (challenges, accepts, denials).
    pub handshake_bytes_out: u64,
    /// Challenges issued.
    pub challenges: u64,
    /// Connections accepted.
    pub accepted: u64,
    /// Denials sent.
    pub denied: u64,
    /// Datagrams refused.
    pub refused: u64,
    /// Replies dropped because the reply queue was full.
    pub replies_dropped: u64,
    /// Handshakes reported for approval.
    pub approvals_requested: u64,
    /// Handshakes not reported because every approval slot was waiting.
    pub approvals_dropped: u64,
    /// Responses refused as replays of closed connections.
    pub replays: u64,
}

/// A handshake waiting for approval.
#[derive(Clone, Copy, Debug)]
struct Pending {
    active: bool,
    generation: u32,
    address: Endpoint,
    nonce: u64,
    issued: u64,
    key: u64,
    len: usize,
    payload: [u8; MAX_CONNECT_PAYLOAD],
}

/// A recently closed or rejected handshake, remembered for the challenge
/// lifetime so a copy of its response cannot reopen it.
#[derive(Clone, Copy, Debug)]
struct Recent {
    address: Endpoint,
    nonce: u64,
    expires_us: u64,
    rejected: Option<u8>,
}

#[derive(Clone, Copy, Debug)]
struct Reply {
    to: Endpoint,
    len: usize,
    bytes: [u8; REPLY_BYTES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Connected,
    /// Waiting for reliable data to be acknowledged before closing.
    Draining {
        code: u8,
        deadline_us: u64,
    },
    /// Sending disconnect packets.
    Closing {
        code: u8,
        repeats: u8,
    },
}

#[derive(Debug)]
struct Slot {
    generation: u32,
    state: SlotState,
    address: Endpoint,
    nonce: u64,
    issued: u64,
    key: u64,
    last_receive_us: u64,
    transport: Option<Transport>,
}

impl Slot {
    const fn live(&self) -> bool {
        matches!(
            self.state,
            SlotState::Connected | SlotState::Draining { .. }
        )
    }
}

/// Inputs to a token or a session key, in a fixed layout.
fn mac_input(
    domain: u8,
    protocol_id: u64,
    address: &Endpoint,
    nonce: u64,
    issued_us: u64,
) -> [u8; 43] {
    let mut input = [0u8; 43];
    let mut w = ByteWriter::new(&mut input);
    // The array is exactly the size of what is written, so none of these
    // writes can run out of room.
    let _ = w.put_u8(domain);
    let _ = w.put_u64(protocol_id);
    let _ = w.put_bytes(address);
    let _ = w.put_u64(nonce);
    let _ = w.put_u64(issued_us);
    input
}

/// The server side: accepts clients, keeps a [`Transport`] per client.
pub struct Server {
    config: ServerConfig,
    layout: u64,
    /// The secret retired by the last rotation, and when it was retired.
    previous: Option<([u8; 16], u64)>,
    slots: Vec<Slot>,
    pending: Vec<Pending>,
    recent: VecDeque<Recent>,
    recent_limit: usize,
    replies: VecDeque<Reply>,
    events: VecDeque<ServerEvent>,
    cursor: usize,
    stats: ServerStats,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("protocol_id", &self.config.protocol_id)
            .field("version", &self.config.version)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// A server with no clients.
    ///
    /// # Errors
    /// [`TransportConfigError`] when the transport configuration cannot work.
    pub fn new(config: ServerConfig) -> Result<Self, TransportConfigError> {
        config.transport.validate()?;
        let slots = (0..config.max_clients)
            .map(|_| Slot {
                generation: 0,
                state: SlotState::Free,
                address: [0; 18],
                nonce: 0,
                issued: 0,
                key: 0,
                last_receive_us: 0,
                transport: None,
            })
            .collect();
        let pending = (0..config.max_clients)
            .map(|_| Pending {
                active: false,
                generation: 0,
                address: [0; 18],
                nonce: 0,
                issued: 0,
                key: 0,
                len: 0,
                payload: [0; MAX_CONNECT_PAYLOAD],
            })
            .collect();
        let recent_limit = usize::from(config.max_clients).saturating_mul(2).max(16);
        Ok(Self {
            layout: config.transport.layout_digest(),
            previous: None,
            slots,
            pending,
            recent: VecDeque::with_capacity(recent_limit),
            recent_limit,
            replies: VecDeque::with_capacity(MAX_PENDING_REPLIES),
            events: VecDeque::new(),
            cursor: 0,
            stats: ServerStats::default(),
            config,
        })
    }

    /// Counters so far.
    #[must_use]
    pub const fn stats(&self) -> ServerStats {
        self.stats
    }

    /// Replaces the secret. Tokens minted under the old one stay valid
    /// for one more challenge lifetime.
    pub const fn rotate_secret(&mut self, secret: [u8; 16], now_us: u64) {
        self.previous = Some((self.config.secret, now_us));
        self.config.secret = secret;
    }

    /// The next event, oldest first.
    pub fn poll_event(&mut self) -> Option<ServerEvent> {
        self.events.pop_front()
    }

    /// Every connected client, in slot order.
    pub fn clients(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.live())
            .map(|(i, s)| ClientId {
                index: u16::try_from(i).unwrap_or(u16::MAX),
                generation: s.generation,
            })
    }

    fn slot(&self, client: ClientId) -> Option<&Slot> {
        self.slots
            .get(usize::from(client.index))
            .filter(|s| s.live() && s.generation == client.generation)
    }

    fn slot_mut(&mut self, client: ClientId) -> Option<&mut Slot> {
        self.slots
            .get_mut(usize::from(client.index))
            .filter(|s| s.live() && s.generation == client.generation)
    }

    /// Where `client` is connected from.
    #[must_use]
    pub fn address(&self, client: ClientId) -> Option<Endpoint> {
        self.slot(client).map(|s| s.address)
    }

    /// `client`'s transport statistics.
    #[must_use]
    pub fn client_stats(&self, client: ClientId) -> Option<TransportStats> {
        self.slot(client)
            .and_then(|s| s.transport.as_ref())
            .map(Transport::stats)
    }

    /// Queues a message to `client`.
    ///
    /// # Errors
    /// [`ConnectionSendError`] when the client is gone or the transport
    /// refuses.
    pub fn send(
        &mut self,
        client: ClientId,
        channel: u8,
        payload: &[u8],
        now_us: u64,
    ) -> Result<(), ConnectionSendError> {
        let slot = self
            .slot_mut(client)
            .filter(|s| s.state == SlotState::Connected)
            .ok_or(ConnectionSendError::NotConnected)?;
        let transport = slot
            .transport
            .as_mut()
            .ok_or(ConnectionSendError::NotConnected)?;
        transport
            .send(channel, payload, now_us)
            .map_err(ConnectionSendError::Send)
    }

    /// The next message from `client`, valid until the next call.
    pub fn next_message(&mut self, client: ClientId) -> Option<Delivered<'_>> {
        self.slot_mut(client)?.transport.as_mut()?.next_message()
    }

    /// Ends `client`'s connection now: disconnect packets go out on the
    /// next calls to [`Server::next_outgoing`], and data still queued is
    /// abandoned.
    pub fn disconnect(&mut self, client: ClientId, code: u8) {
        let repeats = self.config.disconnect_repeats;
        if let Some(slot) = self.slot_mut(client) {
            slot.state = SlotState::Closing { code, repeats };
            let (address, nonce, issued) = (slot.address, slot.nonce, slot.issued);
            self.remember(address, nonce, issued, None);
            self.events.push_back(ServerEvent::Disconnected {
                client,
                address,
                reason: DisconnectReason::Local(code),
            });
        }
    }

    /// Ends `client`'s connection once every reliable message sent to it
    /// has been acknowledged, or after `timeout_us`, whichever is first.
    /// Nothing more may be sent to it meanwhile.
    pub fn disconnect_after_flush(
        &mut self,
        client: ClientId,
        code: u8,
        timeout_us: u64,
        now_us: u64,
    ) {
        if let Some(slot) = self.slot_mut(client) {
            slot.state = SlotState::Draining {
                code,
                deadline_us: now_us.saturating_add(timeout_us),
            };
        }
    }

    fn queue_reply(&mut self, to: Endpoint, bytes: &[u8]) {
        if self.replies.len() >= MAX_PENDING_REPLIES {
            self.stats.replies_dropped = self.stats.replies_dropped.saturating_add(1);
            return;
        }
        let mut reply = Reply {
            to,
            len: bytes.len().min(REPLY_BYTES),
            bytes: [0; REPLY_BYTES],
        };
        if let (Some(dst), Some(src)) = (reply.bytes.get_mut(..reply.len), bytes.get(..reply.len)) {
            dst.copy_from_slice(src);
        }
        self.stats.handshake_bytes_out = self
            .stats
            .handshake_bytes_out
            .saturating_add(u64::try_from(reply.len).unwrap_or(u64::MAX));
        self.replies.push_back(reply);
    }

    /// Queues a denial. Its last field is the server's version for a
    /// version mismatch, the application's code for a rejection, and zero
    /// otherwise.
    fn deny(&mut self, to: Endpoint, nonce: u64, reason: u8, code: u8) {
        let detail = match reason {
            DENY_VERSION => self.config.version,
            DENY_REJECTED => u32::from(code),
            _ => 0,
        };
        let mut bytes = [0u8; DENY_BYTES];
        let mut w = ByteWriter::new(&mut bytes);
        let _ = w.put_u8(TAG_DENY);
        let _ = w.put_u64(nonce);
        let _ = w.put_u8(reason);
        let _ = w.put_u32(detail);
        self.stats.denied = self.stats.denied.saturating_add(1);
        self.queue_reply(to, &bytes);
    }

    fn accept_reply(&mut self, to: Endpoint, nonce: u64, key: u64, index: u16) {
        let mut bytes = [0u8; ACCEPT_BYTES];
        let mut w = ByteWriter::new(&mut bytes);
        let _ = w.put_u8(TAG_ACCEPT);
        let _ = w.put_u64(nonce);
        let _ = w.put_u64(key);
        let _ = w.put_u16(index);
        self.queue_reply(to, &bytes);
    }

    /// Reads one received datagram from `from`.
    ///
    /// # Errors
    /// [`ConnectionError`] naming why it was refused; a refused datagram
    /// changes nothing except, for an expired token, queueing a denial.
    pub fn receive(
        &mut self,
        now_us: u64,
        from: Endpoint,
        bytes: &[u8],
    ) -> Result<(), ConnectionError> {
        let result = self.dispatch(now_us, from, bytes);
        if result.is_err() {
            self.stats.refused = self.stats.refused.saturating_add(1);
        }
        result
    }

    fn dispatch(
        &mut self,
        now_us: u64,
        from: Endpoint,
        bytes: &[u8],
    ) -> Result<(), ConnectionError> {
        let mut r = ByteReader::new(bytes);
        let tag = r.u8("tag")?;
        match tag {
            TAG_REQUEST | TAG_RESPONSE => {
                self.stats.handshake_bytes_in = self
                    .stats
                    .handshake_bytes_in
                    .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
                let hello = read_hello(&mut r, tag == TAG_RESPONSE)?;
                self.handshake(now_us, from, &hello)
            }
            TAG_DATA => {
                let key = r.u64("session key")?;
                let index = self.live_slot_for(from, key)?;
                let Some(slot) = self.slots.get_mut(index) else {
                    return Err(ConnectionError::UnknownSender);
                };
                let Some(transport) = slot.transport.as_mut() else {
                    return Err(ConnectionError::UnknownSender);
                };
                let packet = bytes.get(DATA_PREFIX_BYTES..).unwrap_or(&[]);
                transport.receive_packet(now_us, packet)?;
                slot.last_receive_us = now_us;
                Ok(())
            }
            TAG_DISCONNECT => {
                let key = r.u64("session key")?;
                let code = r.u8("code")?;
                r.finish("disconnect")?;
                let index = self.live_slot_for(from, key)?;
                self.close(index, DisconnectReason::Remote(code));
                Ok(())
            }
            TAG_CHALLENGE | TAG_ACCEPT | TAG_DENY => Err(ConnectionError::Unexpected { tag }),
            _ => Err(
                DecodeError::new(0, "tag", DecodeErrorKind::UnknownTag { value: tag.into() })
                    .into(),
            ),
        }
    }

    fn live_slot_for(&self, from: Endpoint, key: u64) -> Result<usize, ConnectionError> {
        let index = self
            .slots
            .iter()
            .position(|s| s.live() && s.address == from)
            .ok_or(ConnectionError::UnknownSender)?;
        if self.slots.get(index).is_some_and(|s| s.key == key) {
            Ok(index)
        } else {
            Err(ConnectionError::WrongSessionKey)
        }
    }

    fn token(&self, secret: &[u8; 16], from: &Endpoint, nonce: u64, issued_us: u64) -> u64 {
        siphash24(
            secret,
            &mac_input(1, self.config.protocol_id, from, nonce, issued_us),
        )
    }

    fn handshake(
        &mut self,
        now_us: u64,
        from: Endpoint,
        hello: &Hello<'_>,
    ) -> Result<(), ConnectionError> {
        if hello.protocol_id != self.config.protocol_id {
            return Err(ConnectionError::WrongProtocol {
                found: hello.protocol_id,
            });
        }
        if hello.version != self.config.version {
            self.deny(from, hello.nonce, DENY_VERSION, 0);
            return Ok(());
        }
        if hello.layout != self.layout {
            self.deny(from, hello.nonce, DENY_LAYOUT, 0);
            return Ok(());
        }
        let existing = self
            .slots
            .iter()
            .position(|s| s.live() && s.address == from);
        let Some((issued, token)) = hello.challenge else {
            // A request: answer statelessly.
            let has_room =
                existing.is_some() || self.slots.iter().any(|s| s.state == SlotState::Free);
            if !has_room {
                self.deny(from, hello.nonce, DENY_FULL, 0);
                return Ok(());
            }
            let token = self.token(&self.config.secret, &from, hello.nonce, now_us);
            let mut bytes = [0u8; CHALLENGE_BYTES];
            let mut w = ByteWriter::new(&mut bytes);
            let _ = w.put_u8(TAG_CHALLENGE);
            let _ = w.put_u64(hello.nonce);
            let _ = w.put_u64(now_us);
            let _ = w.put_u64(token);
            self.stats.challenges = self.stats.challenges.saturating_add(1);
            self.queue_reply(from, &bytes);
            return Ok(());
        };
        // A response: verify the token before anything is claimed.
        let lifetime = self.config.challenge_lifetime_us;
        let secret = if token == self.token(&self.config.secret, &from, hello.nonce, issued) {
            self.config.secret
        } else {
            match self.previous {
                Some((old, retired))
                    if now_us.saturating_sub(retired) <= lifetime
                        && token == self.token(&old, &from, hello.nonce, issued) =>
                {
                    old
                }
                _ => return Err(ConnectionError::InvalidToken),
            }
        };
        if issued > now_us || now_us.saturating_sub(issued) > lifetime {
            self.deny(from, hello.nonce, DENY_EXPIRED, 0);
            return Err(ConnectionError::ExpiredToken);
        }
        let key = siphash24(
            &secret,
            &mac_input(2, self.config.protocol_id, &from, hello.nonce, issued),
        );
        if let Some(index) = existing
            && self
                .slots
                .get(index)
                .is_some_and(|s| s.nonce == hello.nonce)
        {
            // The accept was lost; say it again.
            let index16 = u16::try_from(index).unwrap_or(u16::MAX);
            let key = self.slots.get(index).map_or(key, |s| s.key);
            self.accept_reply(from, hello.nonce, key, index16);
            return Ok(());
        }
        if let Some(recent) = self
            .recent
            .iter()
            .find(|r| r.address == from && r.nonce == hello.nonce)
        {
            // This handshake already ended. A rejection is repeated, one
            // reply per response; anything else is a replay.
            if let Some(code) = recent.rejected {
                self.deny(from, hello.nonce, DENY_REJECTED, code);
                return Ok(());
            }
            self.stats.replays = self.stats.replays.saturating_add(1);
            return Err(ConnectionError::Replayed);
        }
        if self.config.require_approval {
            self.request_approval(from, hello, issued, key);
            return Ok(());
        }
        self.admit(now_us, from, hello.nonce, issued, key)
            .map(|_| ())
    }

    /// Records a handshake for the application to approve, once.
    fn request_approval(&mut self, from: Endpoint, hello: &Hello<'_>, issued: u64, key: u64) {
        let waiting = self
            .pending
            .iter()
            .any(|p| p.active && p.address == from && p.nonce == hello.nonce);
        if waiting {
            return;
        }
        let Some((index, entry)) = self.pending.iter_mut().enumerate().find(|(_, p)| !p.active)
        else {
            // The client repeats its response; it is reported once a
            // request ahead of it has been answered or has expired.
            self.stats.approvals_dropped = self.stats.approvals_dropped.saturating_add(1);
            return;
        };
        entry.active = true;
        entry.generation = entry.generation.wrapping_add(1);
        entry.address = from;
        entry.nonce = hello.nonce;
        entry.issued = issued;
        entry.key = key;
        entry.len = hello.payload.len().min(MAX_CONNECT_PAYLOAD);
        if let (Some(dst), Some(src)) = (
            entry.payload.get_mut(..entry.len),
            hello.payload.get(..entry.len),
        ) {
            dst.copy_from_slice(src);
        }
        let request = RequestId {
            index: u16::try_from(index).unwrap_or(u16::MAX),
            generation: entry.generation,
        };
        self.stats.approvals_requested = self.stats.approvals_requested.saturating_add(1);
        self.events.push_back(ServerEvent::ApprovalRequested {
            request,
            address: from,
        });
    }

    fn pending_index(&self, request: RequestId) -> Option<usize> {
        let index = usize::from(request.index);
        self.pending
            .get(index)
            .filter(|p| p.active && p.generation == request.generation)
            .map(|_| index)
    }

    /// The connect payload a waiting request carried.
    #[must_use]
    pub fn connect_payload(&self, request: RequestId) -> Option<&[u8]> {
        let entry = self.pending.get(self.pending_index(request)?)?;
        entry.payload.get(..entry.len)
    }

    /// Admits a waiting request: the client gets a slot and is told so.
    ///
    /// # Errors
    /// [`ApprovalError`] when the request is not waiting, or no slot is
    /// free (the client is told the server is full).
    pub fn approve(&mut self, request: RequestId, now_us: u64) -> Result<ClientId, ApprovalError> {
        let index = self
            .pending_index(request)
            .ok_or(ApprovalError::UnknownRequest)?;
        let Some(entry) = self.pending.get_mut(index) else {
            return Err(ApprovalError::UnknownRequest);
        };
        entry.active = false;
        let (address, nonce, issued, key) = (entry.address, entry.nonce, entry.issued, entry.key);
        self.admit(now_us, address, nonce, issued, key)
            .ok()
            .flatten()
            .ok_or(ApprovalError::ServerFull)
    }

    /// Refuses a waiting request: the client is told, with `code`, and a
    /// repeat of its response is refused the same way.
    pub fn reject(&mut self, request: RequestId, code: u8) {
        let Some(index) = self.pending_index(request) else {
            return;
        };
        let Some(entry) = self.pending.get_mut(index) else {
            return;
        };
        entry.active = false;
        let (address, nonce, issued) = (entry.address, entry.nonce, entry.issued);
        self.remember(address, nonce, issued, Some(code));
        self.deny(address, nonce, DENY_REJECTED, code);
    }

    /// Gives a verified handshake a slot. `Ok(None)` means the server was
    /// full and the client was told so.
    fn admit(
        &mut self,
        now_us: u64,
        from: Endpoint,
        nonce: u64,
        issued: u64,
        key: u64,
    ) -> Result<Option<ClientId>, ConnectionError> {
        if let Some(index) = self
            .slots
            .iter()
            .position(|s| s.live() && s.address == from)
        {
            self.close(index, DisconnectReason::Replaced);
        }
        let Some(index) = self.slots.iter().position(|s| s.state == SlotState::Free) else {
            self.deny(from, nonce, DENY_FULL, 0);
            return Ok(None);
        };
        let transport = Transport::new(self.config.transport.clone())
            .map_err(|_| ConnectionError::Unexpected { tag: TAG_RESPONSE })?;
        let Some(slot) = self.slots.get_mut(index) else {
            return Err(ConnectionError::Unexpected { tag: TAG_RESPONSE });
        };
        slot.generation = slot.generation.wrapping_add(1);
        slot.state = SlotState::Connected;
        slot.address = from;
        slot.nonce = nonce;
        slot.issued = issued;
        slot.key = key;
        slot.last_receive_us = now_us;
        slot.transport = Some(transport);
        let client = ClientId {
            index: u16::try_from(index).unwrap_or(u16::MAX),
            generation: slot.generation,
        };
        self.stats.accepted = self.stats.accepted.saturating_add(1);
        self.events.push_back(ServerEvent::Connected {
            client,
            address: from,
        });
        self.accept_reply(from, nonce, key, client.index);
        Ok(Some(client))
    }

    /// Remembers a handshake that ended, until its token expires.
    fn remember(&mut self, address: Endpoint, nonce: u64, issued: u64, rejected: Option<u8>) {
        if self.recent.len() >= self.recent_limit {
            self.recent.pop_front();
        }
        self.recent.push_back(Recent {
            address,
            nonce,
            expires_us: issued.saturating_add(self.config.challenge_lifetime_us),
            rejected,
        });
    }

    /// Frees a slot at once, without disconnect packets, and reports it.
    fn close(&mut self, index: usize, reason: DisconnectReason) {
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        let live = slot.live();
        let (address, nonce, issued) = (slot.address, slot.nonce, slot.issued);
        if live {
            self.events.push_back(ServerEvent::Disconnected {
                client: ClientId {
                    index: u16::try_from(index).unwrap_or(u16::MAX),
                    generation: slot.generation,
                },
                address,
                reason,
            });
        }
        slot.state = SlotState::Free;
        slot.transport = None;
        if live {
            self.remember(address, nonce, issued, None);
        }
    }

    /// Advances timers: drops silent clients and finishes draining ones.
    pub fn update(&mut self, now_us: u64) {
        let timeout = self.config.timeout_us;
        let repeats = self.config.disconnect_repeats;
        for index in 0..self.slots.len() {
            let Some(slot) = self.slots.get_mut(index) else {
                continue;
            };
            if slot.live() && now_us.saturating_sub(slot.last_receive_us) > timeout {
                self.close(index, DisconnectReason::TimedOut);
                continue;
            }
            if let SlotState::Draining { code, deadline_us } = slot.state {
                let flushed = slot
                    .transport
                    .as_ref()
                    .is_none_or(|t| t.unacked_reliable() == 0);
                if flushed || now_us >= deadline_us {
                    let client = ClientId {
                        index: u16::try_from(index).unwrap_or(u16::MAX),
                        generation: slot.generation,
                    };
                    let (address, nonce, issued) = (slot.address, slot.nonce, slot.issued);
                    slot.state = SlotState::Closing { code, repeats };
                    self.remember(address, nonce, issued, None);
                    self.events.push_back(ServerEvent::Disconnected {
                        client,
                        address,
                        reason: DisconnectReason::Local(code),
                    });
                }
            }
        }
        // Requests and memories outlive their tokens by nothing.
        let lifetime = self.config.challenge_lifetime_us;
        for entry in &mut self.pending {
            if entry.active && now_us.saturating_sub(entry.issued) > lifetime {
                entry.active = false;
            }
        }
        self.recent.retain(|r| r.expires_us >= now_us);
    }

    /// Writes the next datagram to send into `out`. Call until it returns
    /// `None`, once per tick, after [`Server::update`]. Clients are served
    /// in turn so one busy client cannot starve the rest.
    ///
    /// # Errors
    /// [`EncodeError`] when `out` cannot hold a full packet.
    pub fn next_outgoing(
        &mut self,
        now_us: u64,
        out: &mut [u8],
    ) -> Result<Option<Outgoing>, EncodeError> {
        if let Some(reply) = self.replies.pop_front() {
            let src = reply.bytes.get(..reply.len).unwrap_or(&[]);
            ByteWriter::new(out).put_bytes(src)?;
            return Ok(Some(Outgoing {
                to: reply.to,
                len: reply.len,
            }));
        }
        for slot in &mut self.slots {
            if let SlotState::Closing { code, repeats } = slot.state {
                let len = write_disconnect(out, slot.key, code)?;
                let to = slot.address;
                if repeats <= 1 {
                    slot.state = SlotState::Free;
                    slot.transport = None;
                } else {
                    slot.state = SlotState::Closing {
                        code,
                        repeats: repeats.saturating_sub(1),
                    };
                }
                return Ok(Some(Outgoing { to, len }));
            }
        }
        let count = self.slots.len();
        for step in 0..count {
            let index = self
                .cursor
                .saturating_add(step)
                .checked_rem(count)
                .unwrap_or(0);
            let Some(slot) = self.slots.get_mut(index) else {
                continue;
            };
            if !slot.live() {
                continue;
            }
            let Some(transport) = slot.transport.as_mut() else {
                continue;
            };
            if let Some(len) = write_data(out, slot.key, transport, now_us)? {
                self.cursor = index.saturating_add(1);
                return Ok(Some(Outgoing {
                    to: slot.address,
                    len,
                }));
            }
        }
        Ok(None)
    }
}

/// A request or response, read.
struct Hello<'a> {
    protocol_id: u64,
    version: u32,
    layout: u64,
    nonce: u64,
    /// For a response: the issue time and token it echoes.
    challenge: Option<(u64, u64)>,
    /// For a response: the client's connect payload.
    payload: &'a [u8],
}

fn read_hello<'a>(r: &mut ByteReader<'a>, response: bool) -> Result<Hello<'a>, DecodeError> {
    let protocol_id = r.u64("protocol id")?;
    let version = r.u32("version")?;
    let layout = r.u64("layout")?;
    let nonce = r.u64("nonce")?;
    let (challenge, payload) = if response {
        let issued = r.u64("issued")?;
        let token = r.u64("token")?;
        let max = u16::try_from(MAX_CONNECT_PAYLOAD).unwrap_or(u16::MAX);
        let len = r.u16_in("payload length", 0, max)?;
        let payload = r.bytes(usize::from(len), "connect payload")?;
        (Some((issued, token)), payload)
    } else {
        (None, &[][..])
    };
    let padding = HANDSHAKE_BYTES.saturating_sub(r.position());
    r.zeros(padding, "padding")?;
    r.finish("handshake")?;
    Ok(Hello {
        protocol_id,
        version,
        layout,
        nonce,
        challenge,
        payload,
    })
}

fn write_hello(
    out: &mut [u8],
    config: &ClientConfig,
    layout: u64,
    nonce: u64,
    challenge: Option<(u64, u64)>,
) -> Result<usize, EncodeError> {
    let mut w = ByteWriter::new(out);
    w.put_u8(if challenge.is_some() {
        TAG_RESPONSE
    } else {
        TAG_REQUEST
    })?;
    w.put_u64(config.protocol_id)?;
    w.put_u32(config.version)?;
    w.put_u64(layout)?;
    w.put_u64(nonce)?;
    if let Some((issued, token)) = challenge {
        w.put_u64(issued)?;
        w.put_u64(token)?;
        let len = u16::try_from(config.connect_payload.len()).unwrap_or(u16::MAX);
        w.put_u16(len)?;
        w.put_bytes(&config.connect_payload)?;
    }
    let padding = HANDSHAKE_BYTES.saturating_sub(w.position());
    w.put_zeros(padding)?;
    Ok(w.position())
}

fn write_disconnect(out: &mut [u8], key: u64, code: u8) -> Result<usize, EncodeError> {
    let mut w = ByteWriter::new(out);
    w.put_u8(TAG_DISCONNECT)?;
    w.put_u64(key)?;
    w.put_u8(code)?;
    Ok(w.position())
}

fn write_data(
    out: &mut [u8],
    key: u64,
    transport: &mut Transport,
    now_us: u64,
) -> Result<Option<usize>, EncodeError> {
    let available = out.len();
    let (prefix, body) = out
        .split_at_mut_checked(DATA_PREFIX_BYTES)
        .ok_or(EncodeError {
            needed: DATA_PREFIX_BYTES,
            available,
        })?;
    let Some(len) = transport.next_packet(now_us, body)? else {
        return Ok(None);
    };
    let mut w = ByteWriter::new(prefix);
    w.put_u8(TAG_DATA)?;
    w.put_u64(key)?;
    Ok(Some(len.saturating_add(DATA_PREFIX_BYTES)))
}

/// Where a client is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientState {
    /// Handshaking.
    Connecting,
    /// Connected, as this slot index on the server.
    Connected {
        /// The server's slot for this client.
        index: u16,
    },
    /// Sending disconnect packets; about to be disconnected.
    Closing,
    /// Finished, for this reason.
    Disconnected(DisconnectReason),
}

/// Something that happened to a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientEvent {
    /// The handshake finished.
    Connected {
        /// The server's slot for this client.
        index: u16,
    },
    /// The connection ended, or never started.
    Disconnected(DisconnectReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Requesting,
    Responding { issued: u64, token: u64 },
    Connected { key: u64, index: u16 },
    Closing { key: u64, code: u8, repeats: u8 },
    Disconnected(DisconnectReason),
}

/// The client side of one connection.
pub struct Client {
    config: ClientConfig,
    layout: u64,
    server: Endpoint,
    nonce: u64,
    phase: Phase,
    started_us: u64,
    last_handshake_send_us: Option<u64>,
    last_receive_us: u64,
    transport: Transport,
    events: VecDeque<ClientEvent>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// A client that starts connecting to `server` at `now_us`. `nonce`
    /// must be unpredictable and fresh for every attempt: draw it from a
    /// secure random source.
    ///
    /// # Errors
    /// [`ClientConfigError`] when the transport configuration cannot work
    /// or the connect payload is too long.
    pub fn new(
        config: ClientConfig,
        server: Endpoint,
        nonce: u64,
        now_us: u64,
    ) -> Result<Self, ClientConfigError> {
        if config.connect_payload.len() > MAX_CONNECT_PAYLOAD {
            return Err(ClientConfigError::PayloadTooLarge {
                len: config.connect_payload.len(),
            });
        }
        let transport =
            Transport::new(config.transport.clone()).map_err(ClientConfigError::Transport)?;
        Ok(Self {
            layout: config.transport.layout_digest(),
            config,
            server,
            nonce,
            phase: Phase::Requesting,
            started_us: now_us,
            last_handshake_send_us: None,
            last_receive_us: now_us,
            transport,
            events: VecDeque::new(),
        })
    }

    /// Where the client is.
    #[must_use]
    pub const fn state(&self) -> ClientState {
        match self.phase {
            Phase::Requesting | Phase::Responding { .. } => ClientState::Connecting,
            Phase::Connected { index, .. } => ClientState::Connected { index },
            Phase::Closing { .. } => ClientState::Closing,
            Phase::Disconnected(reason) => ClientState::Disconnected(reason),
        }
    }

    /// The transport's statistics.
    #[must_use]
    pub fn stats(&self) -> TransportStats {
        self.transport.stats()
    }

    /// The next event, oldest first.
    pub fn poll_event(&mut self) -> Option<ClientEvent> {
        self.events.pop_front()
    }

    fn end(&mut self, reason: DisconnectReason) {
        self.phase = Phase::Disconnected(reason);
        self.events.push_back(ClientEvent::Disconnected(reason));
    }

    /// Queues a message to the server.
    ///
    /// # Errors
    /// [`ConnectionSendError`] when not connected or the transport
    /// refuses.
    pub fn send(
        &mut self,
        channel: u8,
        payload: &[u8],
        now_us: u64,
    ) -> Result<(), ConnectionSendError> {
        if !matches!(self.phase, Phase::Connected { .. }) {
            return Err(ConnectionSendError::NotConnected);
        }
        self.transport
            .send(channel, payload, now_us)
            .map_err(ConnectionSendError::Send)
    }

    /// The next message from the server, valid until the next call.
    pub fn next_message(&mut self) -> Option<Delivered<'_>> {
        self.transport.next_message()
    }

    /// Closes the connection: disconnect packets go out on the next calls
    /// to [`Client::next_outgoing`]. Before the handshake finishes, the
    /// attempt is simply abandoned.
    pub fn disconnect(&mut self, code: u8) {
        match self.phase {
            Phase::Connected { key, .. } => {
                self.phase = Phase::Closing {
                    key,
                    code,
                    repeats: self.config.disconnect_repeats,
                };
            }
            Phase::Requesting | Phase::Responding { .. } => self.end(DisconnectReason::Local(code)),
            Phase::Closing { .. } | Phase::Disconnected(_) => {}
        }
    }

    /// Reads one received datagram from `from`.
    ///
    /// # Errors
    /// [`ConnectionError`] naming why it was refused; refusals change
    /// nothing.
    pub fn receive(
        &mut self,
        now_us: u64,
        from: Endpoint,
        bytes: &[u8],
    ) -> Result<(), ConnectionError> {
        if from != self.server {
            return Err(ConnectionError::NotFromServer);
        }
        let mut r = ByteReader::new(bytes);
        let tag = r.u8("tag")?;
        match (tag, self.phase) {
            (TAG_CHALLENGE, Phase::Requesting | Phase::Responding { .. }) => {
                self.expect_nonce(&mut r)?;
                let issued = r.u64("issued")?;
                let token = r.u64("token")?;
                r.finish("challenge")?;
                self.phase = Phase::Responding { issued, token };
                // Answer at once rather than at the next resend interval.
                self.last_handshake_send_us = None;
                self.last_receive_us = now_us;
                Ok(())
            }
            (TAG_ACCEPT, Phase::Requesting | Phase::Responding { .. }) => {
                self.expect_nonce(&mut r)?;
                let key = r.u64("session key")?;
                let index = r.u16("client index")?;
                r.finish("accept")?;
                self.phase = Phase::Connected { key, index };
                self.last_receive_us = now_us;
                self.events.push_back(ClientEvent::Connected { index });
                Ok(())
            }
            (TAG_DENY, Phase::Requesting | Phase::Responding { .. }) => {
                self.expect_nonce(&mut r)?;
                let reason_at = r.position();
                let reason = r.u8("deny reason")?;
                let detail_at = r.position();
                let detail = r.u32("deny detail")?;
                r.finish("deny")?;
                let reason = match reason {
                    DENY_VERSION => DenyReason::VersionMismatch {
                        server_version: detail,
                    },
                    DENY_LAYOUT => DenyReason::LayoutMismatch,
                    DENY_FULL => DenyReason::ServerFull,
                    DENY_REJECTED => DenyReason::Rejected {
                        code: u8::try_from(detail).map_err(|_| {
                            DecodeError::new(
                                detail_at,
                                "deny detail",
                                DecodeErrorKind::OutOfRange {
                                    value: detail.into(),
                                    min: 0,
                                    max: 255,
                                },
                            )
                        })?,
                    },
                    DENY_EXPIRED => {
                        // The challenge went stale; start over.
                        self.phase = Phase::Requesting;
                        self.last_handshake_send_us = None;
                        return Ok(());
                    }
                    other => {
                        return Err(DecodeError::new(
                            reason_at,
                            "deny reason",
                            DecodeErrorKind::UnknownTag {
                                value: other.into(),
                            },
                        )
                        .into());
                    }
                };
                self.end(DisconnectReason::Denied(reason));
                Ok(())
            }
            (TAG_DATA, Phase::Connected { key, .. } | Phase::Closing { key, .. }) => {
                Self::expect_key(&mut r, key)?;
                let packet = bytes.get(DATA_PREFIX_BYTES..).unwrap_or(&[]);
                self.transport.receive_packet(now_us, packet)?;
                self.last_receive_us = now_us;
                Ok(())
            }
            (TAG_ACCEPT, Phase::Connected { .. }) => {
                // A repeated accept: harmless once connected.
                self.expect_nonce(&mut r)?;
                Ok(())
            }
            (TAG_DISCONNECT, Phase::Connected { key, .. } | Phase::Closing { key, .. }) => {
                Self::expect_key(&mut r, key)?;
                let code = r.u8("code")?;
                r.finish("disconnect")?;
                self.end(DisconnectReason::Remote(code));
                Ok(())
            }
            (
                TAG_CHALLENGE | TAG_ACCEPT | TAG_DENY | TAG_DATA | TAG_DISCONNECT | TAG_REQUEST
                | TAG_RESPONSE,
                _,
            ) => Err(ConnectionError::Unexpected { tag }),
            _ => Err(
                DecodeError::new(0, "tag", DecodeErrorKind::UnknownTag { value: tag.into() })
                    .into(),
            ),
        }
    }

    fn expect_nonce(&self, r: &mut ByteReader<'_>) -> Result<(), DecodeError> {
        r.expect_u64("nonce", self.nonce)
    }

    fn expect_key(r: &mut ByteReader<'_>, key: u64) -> Result<(), ConnectionError> {
        let found = r.u64("session key")?;
        if found == key {
            Ok(())
        } else {
            Err(ConnectionError::WrongSessionKey)
        }
    }

    /// Advances timers: handshake and connection timeouts.
    pub fn update(&mut self, now_us: u64) {
        match self.phase {
            Phase::Requesting | Phase::Responding { .. } => {
                if now_us.saturating_sub(self.started_us) > self.config.handshake_timeout_us {
                    self.end(DisconnectReason::HandshakeTimedOut);
                }
            }
            Phase::Connected { .. } => {
                if now_us.saturating_sub(self.last_receive_us) > self.config.timeout_us {
                    self.end(DisconnectReason::TimedOut);
                }
            }
            Phase::Closing { .. } | Phase::Disconnected(_) => {}
        }
    }

    /// Writes the next datagram for the server into `out`. Call until it
    /// returns `None`, once per tick, after [`Client::update`].
    ///
    /// # Errors
    /// [`EncodeError`] when `out` cannot hold a full packet.
    pub fn next_outgoing(
        &mut self,
        now_us: u64,
        out: &mut [u8],
    ) -> Result<Option<usize>, EncodeError> {
        match self.phase {
            Phase::Requesting | Phase::Responding { .. } => {
                let due = self.last_handshake_send_us.is_none_or(|last| {
                    now_us.saturating_sub(last) >= self.config.handshake_resend_us
                });
                if !due {
                    return Ok(None);
                }
                let challenge = match self.phase {
                    Phase::Responding { issued, token } => Some((issued, token)),
                    _ => None,
                };
                let len = write_hello(out, &self.config, self.layout, self.nonce, challenge)?;
                self.last_handshake_send_us = Some(now_us);
                Ok(Some(len))
            }
            Phase::Connected { key, .. } => write_data(out, key, &mut self.transport, now_us),
            Phase::Closing { key, code, repeats } => {
                let len = write_disconnect(out, key, code)?;
                if repeats <= 1 {
                    self.end(DisconnectReason::Local(code));
                } else {
                    self.phase = Phase::Closing {
                        key,
                        code,
                        repeats: repeats.saturating_sub(1),
                    };
                }
                Ok(Some(len))
            }
            Phase::Disconnected(_) => Ok(None),
        }
    }
}
