# renew-net

*Part of [renew](https://github.com/renew-engine/renew), a free and open-source game engine in Rust with a deterministic fixed-point simulation, a Vulkan renderer, and a command line with JSON output. Early development: APIs change between releases.*

API reference: `cargo doc -p renew-net --open` · [Engine overview](https://github.com/renew-engine/renew#readme) · [Website](https://renew-engine.github.io/renew/)

Multiplayer networking without a socket. Two families live here side by
side:

- **Lockstep**: a self-describing wire format for inputs-only multiplayer,
  a session that runs a tick only when every peer's input has arrived, a
  lobby, and a reader that refuses everything it does not understand.
- **Beyond lockstep**: client and server connections with a challenge
  handshake, reliability and channels over unreliable datagrams,
  delta-compressed state replication, client prediction with server
  reconciliation, and rollback for deterministic games. See
  *Beyond lockstep* below.

Neither family owns a socket or reads a clock. Bytes arrive and leave as
slices; time is a number the caller passes in.

A world too large to replicate as state is nearly free to replicate as
"everybody pressed these buttons". That is the whole premise of lockstep,
and this crate is the half of it that turns button presses into bytes and
back without ever learning what a button means.

A departure leaves already confirmed ticks available to `Session::advance`.
If committing one of them reveals a disagreement with a digest received
before the departure, the first disagreement takes precedence. The next
`advance` reports `Desynced` and `Session::desync` identifies the tick.

```rust
use core::num::NonZeroU64;
use renew_net::{MAX_DATAGRAM_BYTES, PeerId, wire};

let sender = PeerId::new(0).expect("seat zero is always in range");
let session = NonZeroU64::new(0x51e3).expect("zero is the pinned illegal session");
// No kind here: each writer knows the kind it writes, so a datagram whose
// bytes disagree with the function that made them cannot be expressed.
let addressing = wire::Addressing { sender, session };

// Three ticks of one-byte inputs, sent as one datagram. Up to eight
// frames ride in every send — the newest plus seven repeats — so seven
// consecutive losses of this peer's stream cost nothing, and no round
// trip recovers them.
let mut out = [0u8; MAX_DATAGRAM_BYTES];
let len = wire::write_inputs(&mut out, addressing, 4_000, 3, 1, &[0b0001, 0b0001, 0b0101])
    .expect("three one-byte frames fit a datagram");

let wire::Body::Inputs(body) = wire::read(&out[..len]).expect("what we just wrote").body else {
    unreachable!()
};
for (tick, frame) in body.iter() {
    // (4000, [0b0001]), (4001, [0b0001]), (4002, [0b0101])
    let _ = (tick, frame);
}
```

## Status

**`bootstrap`.** Interface churn expected; breaking its API costs nothing
yet. The socket that carries any of this is not here and never will be
(see *The socket belongs somewhere else*).

The manifest in [`Cargo.toml`](https://github.com/renew-engine/renew/blob/main/crates/net/Cargo.toml) is authoritative for maturity,
dependencies and core status. This file does not restate them.

## Beyond lockstep

Five public modules serve the designs lockstep does not: an authoritative
server replicating state, clients predicting their own movement, and
peers rolling back a deterministic game. All of them take time as
microseconds from the caller, and every reader is total over hostile
bytes: a refusal is a `codec::DecodeError` naming the field and its byte
offset, and a refused datagram changes nothing.

### `connection`: clients and servers

A `Server` and a `Client` speak a four-step handshake. The client sends a
request (protocol id, version, a digest of its transport layout, and a
nonce it drew from a secure source) padded to 256 bytes. The server keeps
no state for it: it answers with a challenge token, SipHash-2-4 under the
server's secret over the client's address, nonce, protocol and issue
time. Only a client that can receive at the address it claims can echo
the token back, so a spoofed source never claims a slot. Every reply is
smaller than the request that caused it, so the server cannot amplify
traffic toward a forged address. A version or layout mismatch is refused
by name, a full server says so, an expired token sends the client back to
the start, and the secret can be rotated without dropping handshakes in
progress. After the handshake every datagram carries a 64-bit session
key derived from the same inputs. Silent peers time out, idle ones send
keepalives, and a disconnect is either immediate (a few repeated goodbye
packets) or waits for reliable data to be acknowledged first. A client
that restarts from the same address replaces its old connection, and a
copy of a response whose connection has closed is refused for as long as
its token would be valid. A client can send up to 209 bytes of connect
payload (a ticket or credential) inside the response's padding; a server
set to require approval reports each verified handshake to the
application and gives it a slot only when the application approves, so
a host with many addresses cannot fill the server by completing
handshakes alone.

### `transport`: reliability over datagrams

A `Transport` is one end of a channelled conversation. Packets carry a
16-bit sequence, the newest sequence received, and 32 bits acknowledging
the 32 before it, so an acknowledgement survives heavy loss without
being resent. When more packets arrive between two sends than one
acknowledgement reaches, the receiver sends extra acknowledgements for
the older ones, so a fast sender is never told it lost what arrived.
Round trip and its variation are estimated as in RFC 6298, minus the
time the remote held each acknowledgement. A packet is declared lost
only when a later one has been acknowledged and a round trip plus a
reordering window has passed; a loss that turns out to be lateness is
taken back and widens the window. A lost packet's reliable contents are
resent at once rather than at the timeout. Channels are unreliable,
unreliable sequenced (never delivers older than it already has),
reliable unordered (exactly once, as soon as complete) and reliable
ordered (exactly once, in order). Messages up to 256 KiB are split into
fragments and reassembled. A token bucket caps bytes per second;
channels share it by strict priority tiers and, within a tier, by
weight; unreliable messages can carry a time to live; an unthrottled
sender stops at 128 packets per instant. Every window and queue is
bounded. Each reliable channel has one largest message of receive buffer
held back for the message it is waiting on, so a lost packet can never
leave an ordered channel full of messages it cannot deliver. A packet
that does not fit is deferred: its reliable chunks that fit are kept, its
unreliable chunks are dropped, and it is left unacknowledged for the
sender to resend. An unreliable message whose fragments stop arriving is
abandoned after 5 seconds or 1024 newer messages. A packet with
conflicting fragment counts for one message is refused before delivery.

### `replicate`: state replication

A `Schema` describes each entity type as quantised fields with bit
widths, optionally a short signed delta width, and a ceiling. The server
fills a `World` each tick, and a `SnapshotSender` per client writes it as
a delta against the newest snapshot that client acknowledged (a full
snapshot when there is none or it is too old): entities created, removed,
or updated field by field, ids delta-coded in ascending order. A
caller-supplied `Interest` decides which entities each client sees and
their priority; a priority accumulator decides what fits a byte budget,
so nothing starves, and every entity carries the tick its values are
current as of. Creations and removals the client may already hold are
always written before new ones, so a burst of removals cannot make a
fresh entity blink out. The `SnapshotReceiver` keeps a few decoded
snapshots as baselines, refuses anything malformed by name, and lists the
entity ids each snapshot created and removed. Every snapshot carries an
8-bit epoch, so a receiver kept across a level change follows a newly
created sender with a newer epoch. Quantisers cover
ranges, signed values, vectors, octahedral unit vectors and
smallest-three quaternions, each with its worst-case error stated.
Interpolation runs on one `PlaybackClock` per connection, fed by every
snapshot's arrival, which adapts its delay to measured jitter and nudges
its rate rather than snapping; each entity keeps a `SampleTrack` sampled
against that clock, so objects that move together are drawn at the same
moment.

### `predict`: prediction and reconciliation

A client `Predictor` applies its own inputs immediately and remembers
the state each produced. When the server's state arrives with the newest
input it applied, the client drops what the server has seen, compares,
and on a mismatch rewinds to the server's state and replays the rest.
The server's `InputQueue` accepts redundant, reordered inputs, keeps a
small jitter buffer, hands out one input per tick in order, repeats the
last for a few ticks when the next is late and then falls back to a
neutral input, and skips ahead when the buffer only adds latency. Its
smoothed depth goes back to the client, whose `TickPacer` nudges the
client's tick interval by a few percent so its inputs arrive just in
time. A `CorrectionSmoother` hides the visual jump of a correction, and
an input-batch codec carries every unacknowledged input in each
datagram.

### `rollback`: deterministic games

A `RollbackSession` runs a deterministic game ahead of the network.
Local inputs are scheduled after a configurable input delay; remote
inputs that have not arrived are predicted to repeat their last value.
When a real input differs from its prediction, the session loads the
state saved before that frame and steps forward again through the
caller's `RollbackGame` (save, load, step, digest). Each datagram
repeats every input the peer has not acknowledged, carries the sender's
frame for time synchronisation (`recommended_wait_frames` tells the peer
that is ahead to slow down), and carries a confirmed digest, so a desync
is reported with the frame and both digests. The prediction window is
bounded: a session that would run too far ahead stalls instead.

### Measured on a simulated network

The integration tests run everything over a seeded simulated network
with loss, duplication, reordering, latency and jitter (`tests/support`).
Run them with `--nocapture` to print these figures:

| Scenario | Result |
|---|---|
| Reliable ordered stream, 20% loss, 1% duplication, 2% reordering, 50 ms + 0-10 ms one way | 2000 messages (629 KB, some of seven fragments) delivered exactly once and in order in 6.8 s; 1.58 wire bytes per payload byte; loss estimated at 21.4% with 20.7% actually dropped |
| Reliable unordered stream, 20% loss | every message exactly once; 90 of 1000 delivered ahead of an earlier one rather than waiting |
| Perfect link, sender unthrottled, 500-byte reliable messages | 15,000 packets, none declared lost, no chunk resent |
| No loss, 50 ms + 0-20 ms one way, 5% held back another 50 ms, 1 MB/s | 12,961 packets, none declared lost, 14 chunks resent by timeout |
| 48 KiB receive buffer, 1 MiB/s, 50 ms one way, first data packet lost | 9871 of 9977 ordered messages delivered in 10 s (the rest in flight); 326 packets deferred |
| Unreliable sequenced and unreliable, 10% loss, 10% duplication, 10% reordering | sequenced never went backwards (439 of 600 delivered); unreliable never duplicated (541 of 600) |
| 200 KiB reliable message (201 fragments), 10% loss, 25 ms one way | reassembled intact after 15 ticks with 54 chunks resent |
| Send budget of 32 KiB/s, three saturated channels | 32.8 KiB/s sent; the high-priority channel got everything it asked for; weights 3:1 split the rest 3.01:1 |
| Round trip on 60 ms + 0-20 ms one way, 60 Hz ticks | smoothed 153 ms, variation 8 ms, minimum 133 ms (tick quantisation included) |
| Eight clients connecting, 15% loss, 40-50 ms one way | all connected within 333 ms |
| 2000 forged requests from random addresses | 512,000 bytes in, 50,000 out (0.1x); no slot claimed |
| Snapshots of 64 entities, 50 ms + 10 ms jitter | full 941 B; delta 127 B at 0%, 128 B at 5% and 131 B at 20% loss; the client matched the server on every decode |
| Snapshot budget of 160 B, 48 entities all moving | never exceeded; the longest any entity waited was 7 ticks |
| Interpolation under 15 ms jitter | 99.98% of frames interpolated; the delay settled at 52 ms (36 ms on a calm link, 79 ms with 11 ms of measured jitter) |
| Prediction, 50 ms + 0-15 ms one way, 10% loss, a knockback every 2 s | client and server agree at the end; deepest replay 10 inputs; tick pacing held the server's input buffer at 2.7 inputs (target 2) against 3.8 unpaced |
| Rollback at 60 Hz, input delay 2 | no rollbacks at 0 ms; at 50 ms one way, 140 rollbacks of depth 1 in 600 frames; with 15 ms jitter and 10% loss added, average depth 2.15, deepest 4, no stalls |

### What is not there

- **No encryption and no authentication of content.** The challenge
  stops off-path address spoofing and the session key stops off-path
  injection. Anything on the path can read, forge or replay.
- **No congestion control.** The send rate is configured (and can be
  changed at run time); the transport does not probe the path's
  capacity.
- **No path MTU discovery.** Packets default to 1184 bytes so a
  connection datagram fits the 1200-byte floor.
- **No NAT traversal, relays or matchmaking.** One server layout serves
  every client, and a connection cannot move to a new address.
- **Replication:** field values are integers the caller quantises; there
  is no reflection over game types, no per-field conditions, no dormancy
  and no spatial relevancy helper (relevance is a per-entity callback).
  Each client's sender keeps its own copy of what it sent, so encoding
  cost grows with clients times entities: 64 clients and 4096 entities
  take about 5.5 ms per server tick when nothing changes, measured in a
  release build.
- **Rollback:** a player cannot leave mid-session (a silent peer stalls
  the others at the prediction window and the caller decides when to
  end), there are no spectators, and prediction always repeats the last
  input.

## Lockstep contract

- **State never crosses this wire.** Only inputs do. What a legal input
  *is* remains the game's question: inputs are opaque fixed-width bytes
  here.
- **Every frame is addressed by an absolute tick**, never a delta and
  never a sequence number. Arrival order, duplication and loss cannot
  reach any value this crate hands out.
- **One byte string per fact.** The format admits exactly one spelling of
  anything it can carry, and `read` *proves* that rather than trusting it:
  length equality rather than a lower bound, one accepted version, closed
  enumerations, and every reserved byte proven zero. A test flips every
  bit of every byte of every kind and asserts that no mutation yields a
  second spelling of the same datagram.
- **The reader is total** over every possible byte string. It allocates
  nothing, panics on nothing, and holds no state. A fuzz target holds both
  that and the re-encoding claim above as its oracle; the corpus it
  produced is committed and replayed on every push, on the stable
  toolchain, so the claim is gated rather than scheduled.
- **A writer cannot mint what the reader would refuse** — the ceilings are
  enforced in argument types where they can be, and in a refusal where
  they cannot. `write_inputs` refuses rather than truncating, because a
  silently shorter run would be a second spelling of a shorter fact.
- **Chat cannot touch the simulation.** It travels on this wire and
  nowhere near a `Session`, which refuses a chat datagram by name. The
  separation is structural rather than a rule: there is no field on a
  session that could hold a message. A test floods a session with two
  hundred of them and asserts the tick, the input fingerprint and the
  outcome are all unmoved.
- **This crate owns no socket, reads no clock, and spawns nothing.**

## Ceilings, and which of them are types

| | | |
|---|---|---|
| `MAX_PEERS` | 8 | **a type decision.** `PeerSet` is one byte because of it, and so is a tick's arrival mask. A ninth seat is a change to those types, not an edit to a number |
| `MAX_INPUT_BYTES` | 16 | the widest one peer's input may be, per tick |
| `INPUT_REDUNDANCY` | 8 | the most frames one datagram may carry — the newest plus up to seven repeats, which is the whole of the loss story |
| `INPUT_WINDOW` | 64 | how far ahead of the pending tick a peer's inputs may buffer; a power of two so a ring index is a mask |
| `MAX_DATAGRAM_BYTES` | 192 | derived rather than chosen: the sixteen-byte header plus **the widest body of any kind**, which is a full eight-seat `Roster` at 176. An `Inputs` run at both its ceilings comes to 156 and set this number until the lobby landed; the composition is asserted where it is defined, over every kind, so a ceiling cannot move without the constant following it |

192 bytes sits well inside `MTU_FLOOR`, the 1,200-byte path this protocol
assumes. Nothing enforces that at run time — it is asserted at compile
time, because a ceiling raised past it would produce datagrams that vanish
on some paths and arrive on others, and that reads as a bug in the
simulation rather than one in the network.

## The socket belongs somewhere else, and that is the design

This crate declares itself simulation code. The engine's structure check
therefore denies it a dependency path to the platform crate at any depth,
in any dependency kind — a graph property rather than a lint, because a
lint matching a definition path is exactly one wrapper deep. So the socket cannot
be here, and it will not be: it belongs behind a default-off feature on
the platform crate, with no dependency edge between the two halves in
either direction, and an application holding both and moving bytes across.
**That half is not built yet** — today this crate is the format and
nothing more.

What that buys is not tidiness. It is that every step of the security
roadmap — an entropy source, a keyed authentication tag, encryption —
lands at the socket seam and changes no line of the code that decides what
a tick means.

## What this is not, stated plainly

**There is no authentication, no confidentiality, and no integrity
protection.** Peer identity is a source address plus a session id.
Anything on the path, or anything able to spoof a rostered peer's address,
is indistinguishable from that peer. Nothing is encrypted, and nothing
detects a datagram modified in flight.

**The deployment this is built for is a LAN, or an explicit invitation
among people who trust each other, over a path the participants control.**
Not public matchmaking, not untrusted peers, not a listening port on an
open host.

**A forged digest can end a session, and blame the wrong peer.** Nothing
authenticates a sender, so a spoofed digest datagram is accepted as that
peer's — and because a digest mismatch is how this protocol detects
divergence, one such packet halts the run for everyone and names an
innocent peer in the report. It is not defended here.

**A spoofed lobby datagram can keep a game from starting.** Seats are
granted to whatever asks and are never released, so eight forged joins
fill a lobby and real players are turned away; a forged roster from the
host's address puts a joiner on parameters the host never sent, and it
then refuses the go-ahead. Neither can cause a divergence — the agreement
fingerprint is checked before tick zero, and a peer that disagrees does
not start — and neither is permanent: a joiner keeps asking until it
starts, so it recovers as soon as the interference stops. Both are
denial, both are undefended, and closing them needs a return-routability
exchange this version does not have.

What *is* defended is amplification. A `Join` is padded to the datagram
ceiling and one join buys exactly one roster, so a host can never be made
to emit more bytes than it was sent — the property is asserted at compile
time and measured by a test, because an earlier version of this crate
claimed it without either and was wrong.

**Cheating is out of scope, and specifically:** information cheating —
seeing what you should not — is *unpreventable* in any inputs-only design,
because every peer necessarily holds the whole world. That is the premise
that makes a large world affordable at all. What the model does give is
narrower and real: state never crosses the wire, so **a cheater can lie to
himself and cannot lie to anyone else.** Nothing a peer sends can change
another peer's world except an input the rules would have accepted from
them.

A reader who assumes lockstep implies anti-cheat will be wrong in an
expensive way, which is why this section is here rather than in a document
nobody downstream reads.

## The format

Little-endian throughout, fixed width, no varints, no optional fields.
Every datagram opens with the same sixteen bytes:

| off | size | field |
|---|---|---|
| 0 | 4 | magic `RNWL` |
| 4 | 2 | wire version — exactly one value is accepted |
| 6 | 1 | kind — `1` Hello, `2` Inputs, `3` Digest, `4` Bye, `5` Chat, `6` Join, `7` Roster, `8` Start |
| 7 | 1 | the claimed sender's seat |
| 8 | 8 | session id — never zero |

Discriminants start at one and the session id is never zero, so an
all-zero buffer names nothing. There is no padding in the header: the
sender byte occupies what would otherwise be one.

Eight bodies follow it — five carried by a session or its chat channel,
and three by the lobby that runs before a session exists. Offsets below
are from the start of the body, so add sixteen for the offset in the
datagram.

The three lobby bodies, stated here because this section is the interop
spec and an implementer needs all eight:

- **`Join` — 176 bytes.** Eight of content, eight of rules, then 160 zero
  bytes. **The padding is a security control, not alignment.** A join
  provokes a roster, and a roster is the widest datagram here; padded to
  the ceiling, the request can never be smaller than the answer, so a
  host cannot be made to emit more than it was sent. Every padding byte
  is proven zero on the way in. A join carries no address: the host reads
  that from the transport, which is the only version that is true under
  NAT.
- **`Roster` — 32 bytes plus 18 per seat**, so 84 at two seats and 176 at
  eight. Seat, peer count, the three tick parameters, three bytes of zero
  padding, then seed, content and rules, then one eighteen-byte opaque
  endpoint per seat in seat order. **Seat zero's endpoint is always
  zero** — a host cannot see its own address from outside, so each
  recipient fills that slot with wherever the roster arrived from.
- **`Start` — 8 bytes.** The agreement fingerprint the host believes
  everyone shares, so a peer holding a stale roster refuses before tick
  zero instead of forking after it.

**`Hello` — 40 bytes.** The parameters a peer claims it is playing under.
They are redundant with the agreement digest by construction, and carried
anyway: the digest decides, the plaintext explains, so a refusal can name
*which* parameter differs.

| off | size | field |
|---|---|---|
| 0 | 8 | `agreement_digest` |
| 8 | 8 | `content` — what assets, an opaque number the engine never computes |
| 16 | 8 | `rules` — what code, the same |
| 24 | 8 | `seed` |
| 32 | 1 | `peer_count` — 2 to 8 |
| 33 | 1 | `input_bytes` — 1 to 16 |
| 34 | 1 | `input_delay` — below 64 |
| 35 | 1 | `digest_period` — at least 1 |
| 36 | 4 | reserved, must be zero |

**`Inputs` — 12 bytes, then `count × input_bytes` more.**

| off | size | field |
|---|---|---|
| 0 | 8 | `first_tick` |
| 8 | 1 | `count` — 1 to 8, the whole run including the newest frame |
| 9 | 1 | `input_bytes` — 1 to 16 |
| 10 | 2 | reserved, must be zero |
| 12 | `count × input_bytes` | the frames, ascending from `first_tick` |

The width rides along so the codec is self-describing and can be fuzzed
with no session at all; a session then proves it against its own
parameter, rather than trusting what arrived.

**`Digest` — 24 bytes.** `tick` at 0, the world's own fingerprint after
that tick at 8, and the sender's running fold of every confirmed input set
at 16.

**`Bye` — 8 bytes.** `tick` at 0: the last tick this peer confirmed.

**`Chat` — 12 bytes, then the message.** `sequence` at 0 (the sender's own
counter, deliberately **not** a tick), `len` at 8, three reserved
bytes at 9, and the message from 12. It is the one kind that is not
simulation state: a session refuses it by name, and a separate channel
carries it, so a message cannot reach a digest or hold a tick up.

The same offsets appear in
[`wire.rs`](https://github.com/renew-engine/renew/blob/main/crates/net/src/wire.rs)
as one named constant each, and a test types a whole datagram out by hand
from *this* table and holds the codec against it — so the two halves of
the crate cannot agree on a layout that this page denies.
