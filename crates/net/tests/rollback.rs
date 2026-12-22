//! Rollback sessions wired to each other through a simulated network.
//!
//! The claims under test: peers that predict, roll back and resimulate
//! through loss, duplication, reordering and jitter still confirm exactly
//! the digests a plain run with every true input produces; rollbacks stay
//! as shallow as the latency allows; a diverged peer is named with the
//! right frame; a silent peer stalls the others at the prediction window
//! and they resume when it returns; and no datagram, however mangled,
//! panics the reader or changes the session when refused.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "test fixtures: a failed fixture is the report, and the arithmetic is on small known values"
)]

mod support;

use std::collections::BTreeMap;

use renew_fixed::Digest;
use renew_net::codec::DecodeErrorKind;
use renew_net::rollback::{
    AdvanceReport, FrameInputs, MAX_PACKET_BYTES, PacketError, RollbackConfig, RollbackConfigError,
    RollbackError, RollbackGame, RollbackSession, Stall, max_run_frames, read_packet,
};
use renew_net::{PeerId, PeerSet};
use support::{Link, LinkConfig, Path, Rng};

const SESSION: u64 = 0x005e_ed0f_a110_c8ed;
const WIDTH: u8 = 2;
const TICK_US: u64 = 16_667;
const INTERVAL: u16 = 10;

fn seat(index: u8) -> PeerId {
    PeerId::new(index).unwrap()
}

fn seats(indices: &[u8]) -> PeerSet {
    indices
        .iter()
        .fold(PeerSet::EMPTY, |set, index| set.with(seat(*index)))
}

// ---- the game -------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    pos: [i64; 4],
    vel: [i64; 4],
    mix: u64,
    frames: u64,
}

/// A few integers driven by every seat's input, in seat order, so a
/// wrong input or a wrong order shows in the digest.
#[derive(Clone, Debug, Default)]
struct Game {
    state: State,
    /// A test hook: nudges the state when this frame is stepped, on one
    /// peer only, to make it diverge.
    perturb_at: Option<u64>,
}

impl RollbackGame for Game {
    type Saved = State;

    fn save(&self, into: &mut State) {
        *into = self.state;
    }

    fn load(&mut self, from: &State) {
        self.state = *from;
    }

    fn step(&mut self, frame: u64, inputs: &FrameInputs) {
        let state = &mut self.state;
        for (seat, bytes, _) in inputs.iter() {
            let i = usize::from(seat.index());
            let turn = i64::from(bytes[0] % 3) - 1;
            state.vel[i] = (state.vel[i] + turn).clamp(-8, 8);
            state.pos[i] += state.vel[i] * (1 + i64::from(bytes[1] & 3));
            let folded =
                u64::from(bytes[0]) | u64::from(bytes[1]) << 8 | u64::from(seat.index()) << 16;
            state.mix = (state.mix.rotate_left(7) ^ folded).wrapping_mul(0x0100_0000_01b3);
        }
        state.frames = frame + 1;
        if self.perturb_at == Some(frame) {
            state.pos[0] += 1;
        }
    }

    fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        for value in self.state.pos.iter().chain(&self.state.vel) {
            digest.write_i64(*value);
        }
        digest.write_u64(self.state.mix);
        digest.write_u64(self.state.frames);
        digest.finish()
    }
}

// ---- scripted inputs ------------------------------------------------

fn mix(value: u64) -> u64 {
    Rng::new(value).next_u64()
}

/// A seat's input at a frame: held for a random few frames, then changed,
/// so predictions are right often and wrong often.
fn script(seat: PeerId, frame: u64) -> [u8; 2] {
    let salt = u64::from(seat.index()) << 40;
    let mut change = frame;
    while change > 0 && !mix(salt ^ change).is_multiple_of(4) {
        change -= 1;
    }
    let value = mix(salt ^ change ^ 0xabcd);
    [value as u8, (value >> 8) as u8]
}

/// The confirmed digests a plain run with every true input produces.
fn reference(players: u8, delay_of: &[u8], frames: u64) -> BTreeMap<u64, u64> {
    let mut game = Game::default();
    let mut digests = BTreeMap::new();
    for frame in 0..frames {
        let mut inputs = FrameInputs::new(players, WIDTH).unwrap();
        for index in 0..players {
            let input = if frame < u64::from(delay_of[usize::from(index)]) {
                [0, 0]
            } else {
                script(seat(index), frame)
            };
            assert!(inputs.set_input(seat(index), &input));
        }
        game.step(frame, &inputs);
        if (frame + 1) % u64::from(INTERVAL) == 0 {
            digests.insert(frame + 1, game.digest());
        }
    }
    digests
}

// ---- a peer and its driver --------------------------------------------

fn config(players: u8, local: &[u8], delay: u8, max_prediction: u8) -> RollbackConfig {
    RollbackConfig {
        players,
        local: seats(local),
        input_bytes: WIDTH,
        input_delay: delay,
        max_prediction,
        digest_interval: INTERVAL,
        session: SESSION,
    }
}

struct Peer {
    session: RollbackSession<State>,
    game: Game,
    /// The remote seat this peer addresses its datagrams to.
    to: PeerId,
    digests: BTreeMap<u64, u64>,
    next_digest: u64,
    last: Option<AdvanceReport>,
}

impl Peer {
    fn new(config: RollbackConfig, to: u8) -> Self {
        Self {
            session: RollbackSession::new(config, State::default).unwrap(),
            game: Game::default(),
            to: seat(to),
            digests: BTreeMap::new(),
            next_digest: u64::from(INTERVAL),
            last: None,
        }
    }

    fn receive(&mut self, link: &mut Link, now: u64) {
        for bytes in link.arrivals(now) {
            self.session
                .receive_packet(&bytes)
                .expect("an honest datagram, however delayed or repeated, is accepted");
        }
    }

    fn tick(&mut self) -> AdvanceReport {
        if self.session.wants_local_input() {
            let frame = self.session.next_local_frame();
            for local in self.session.config().local.iter() {
                let played = self
                    .session
                    .add_local_input(local, &script(local, frame))
                    .unwrap();
                assert_eq!(played, frame);
            }
        }
        let report = self.session.advance(&mut self.game).unwrap();
        while let Some(digest) = self.session.confirmed_digest(self.next_digest) {
            self.digests.insert(self.next_digest, digest);
            self.next_digest += u64::from(INTERVAL);
        }
        self.last = Some(report);
        report
    }

    fn send(&mut self, link: &mut Link, now: u64) {
        let mut out = [0u8; MAX_PACKET_BYTES];
        let len = self.session.next_packet(self.to, &mut out).unwrap();
        link.send(now, &out[..len]);
    }
}

/// One tick of the pair: deliver, step, send.
fn exchange(a: &mut Peer, b: &mut Peer, path: &mut Path, tick: u64) {
    let now = tick * TICK_US;
    a.receive(&mut path.b_to_a, now);
    b.receive(&mut path.a_to_b, now);
    a.tick();
    b.tick();
    a.send(&mut path.a_to_b, now);
    b.send(&mut path.b_to_a, now);
}

/// Runs the pair until both have confirmed `frames` frames.
fn run_until_confirmed(a: &mut Peer, b: &mut Peer, path: &mut Path, frames: u64) -> u64 {
    let mut tick = 0;
    while a.session.confirmed_frame() < frames || b.session.confirmed_frame() < frames {
        exchange(a, b, path, tick);
        tick += 1;
        assert!(tick < frames * 4, "the pair stopped making progress");
    }
    tick
}

struct Scenario {
    players: u8,
    a_local: &'static [u8],
    b_local: &'static [u8],
    delay_a: u8,
    delay_b: u8,
    link: LinkConfig,
    seed: u64,
}

fn run_scenario(scenario: &Scenario, frames: u64) -> (Peer, Peer) {
    let mut a = Peer::new(
        config(scenario.players, scenario.a_local, scenario.delay_a, 8),
        scenario.b_local[0],
    );
    let mut b = Peer::new(
        config(scenario.players, scenario.b_local, scenario.delay_b, 8),
        scenario.a_local[0],
    );
    let mut path = Path::symmetric(scenario.link, scenario.seed);
    run_until_confirmed(&mut a, &mut b, &mut path, frames);
    (a, b)
}

// ---- determinism ----------------------------------------------------

#[test]
fn peers_confirm_the_digests_of_a_run_with_every_true_input() {
    const FRAMES: u64 = 600;
    let scenarios = [
        Scenario {
            players: 2,
            a_local: &[0],
            b_local: &[1],
            delay_a: 2,
            delay_b: 2,
            link: LinkConfig::lossy(50, 15, 10),
            seed: 1,
        },
        // Two seats behind one peer, and peers that disagree on delay.
        Scenario {
            players: 3,
            a_local: &[0],
            b_local: &[1, 2],
            delay_a: 1,
            delay_b: 3,
            link: LinkConfig::lossy(30, 25, 5),
            seed: 2,
        },
    ];
    for scenario in &scenarios {
        let (mut a, mut b) = run_scenario(scenario, FRAMES);
        let mut delay_of = [scenario.delay_b; 4];
        for local in scenario.a_local {
            delay_of[usize::from(*local)] = scenario.delay_a;
        }
        let truth = reference(scenario.players, &delay_of, FRAMES);
        for (frame, digest) in &truth {
            assert_eq!(a.digests.get(frame), Some(digest), "peer a, frame {frame}");
            assert_eq!(b.digests.get(frame), Some(digest), "peer b, frame {frame}");
        }
        assert_eq!(a.session.poll_desync(), None);
        assert_eq!(b.session.poll_desync(), None);
        let stats = a.session.stats();
        assert!(stats.rollbacks > 0, "the network forced no correction");
        assert!(stats.digests_compared >= FRAMES / u64::from(INTERVAL) / 2);

        // The same seed replays the same session, bit for bit.
        let (again, _) = run_scenario(scenario, FRAMES);
        assert_eq!(again.session.digest(), a.session.digest());
        assert_eq!(again.session.stats(), a.session.stats());
    }
}

// ---- rollback depth -------------------------------------------------

fn measure(label: &str, link: LinkConfig, seed: u64) -> renew_net::rollback::RollbackStats {
    const FRAMES: u64 = 600;
    let scenario = Scenario {
        players: 2,
        a_local: &[0],
        b_local: &[1],
        delay_a: 2,
        delay_b: 2,
        link,
        seed,
    };
    let (a, _) = run_scenario(&scenario, FRAMES);
    let stats = a.session.stats();
    let average_x100 = (stats.resimulated_frames * 100)
        .checked_div(stats.rollbacks)
        .unwrap_or(0);
    println!(
        "{label}: {} frames, {} predicted, {} rollbacks, average depth {}.{:02}, max depth {}, {} stalls",
        stats.frames_advanced,
        stats.predicted_frames,
        stats.rollbacks,
        average_x100 / 100,
        average_x100 % 100,
        stats.max_rollback_depth,
        stats.stalls,
    );
    stats
}

#[test]
fn rollback_depth_follows_the_latency() {
    let perfect = measure("60 Hz, 0 ms one way, delay 2", LinkConfig::PERFECT, 3);
    assert_eq!(perfect.rollbacks, 0, "the delay covers a zero-latency link");
    // Only frame 0, stepped before anything has arrived, is a guess.
    assert!(perfect.predicted_frames <= 1);
    assert_eq!(perfect.stalls, 0);

    let clean = LinkConfig {
        latency_us: 50_000,
        ..LinkConfig::PERFECT
    };
    let clean = measure("60 Hz, 50 ms one way, delay 2", clean, 4);
    // Three frames of latency less two of delay: every correction lands
    // exactly one frame late.
    assert!(clean.rollbacks > 100);
    assert_eq!(clean.max_rollback_depth, 1);
    assert_eq!(clean.stalls, 0);

    let rough = measure(
        "60 Hz, 50 ms one way, 15 ms jitter, 10% loss, delay 2",
        LinkConfig::lossy(50, 15, 10),
        5,
    );
    assert!(rough.rollbacks > 0);
    assert!(
        rough.max_rollback_depth <= 8,
        "never past the prediction window"
    );
    assert!(
        rough.resimulated_frames <= rough.rollbacks * 4,
        "average depth stays within a few frames"
    );
}

// ---- desync ---------------------------------------------------------

#[test]
fn a_diverged_peer_is_named_at_the_first_digest_after_the_divergence() {
    let mut a = Peer::new(config(2, &[0], 2, 8), 1);
    let mut b = Peer::new(config(2, &[1], 2, 8), 0);
    b.game.perturb_at = Some(25);
    let link = LinkConfig {
        latency_us: 20_000,
        ..LinkConfig::PERFECT
    };
    let mut path = Path::symmetric(link, 6);
    for tick in 0..120 {
        exchange(&mut a, &mut b, &mut path, tick);
    }
    let seen_by_a = a.session.poll_desync().expect("a reports the divergence");
    let seen_by_b = b.session.poll_desync().expect("b reports it too");
    assert_eq!(
        seen_by_a.frame, 30,
        "frames 10 and 20 agreed; 30 is after frame 25"
    );
    assert_eq!(seen_by_b.frame, 30);
    assert_eq!(seen_by_a.peer, seat(1));
    assert_eq!(seen_by_b.peer, seat(0));
    assert_eq!(seen_by_a.local, seen_by_b.remote);
    assert_eq!(seen_by_a.remote, seen_by_b.local);
    assert_ne!(seen_by_a.local, seen_by_a.remote);
    let truth = reference(2, &[2, 2], 30);
    assert_eq!(Some(seen_by_a.local), truth.get(&30).copied());
    assert!(a.session.stats().desyncs >= 1);
}

// ---- stalling -------------------------------------------------------

#[test]
fn a_silent_peer_stalls_the_other_at_the_window_and_both_resume() {
    let mut a = Peer::new(config(2, &[0], 2, 8), 1);
    let mut b = Peer::new(config(2, &[1], 2, 8), 0);
    let mut path = Path::symmetric(LinkConfig::PERFECT, 7);
    let mut tick = 0;
    while tick < 30 {
        exchange(&mut a, &mut b, &mut path, tick);
        tick += 1;
    }
    // b goes silent: it neither steps nor sends nor reads.
    let mut stalled = 0;
    for _ in 0..40 {
        let now = tick * TICK_US;
        a.receive(&mut path.b_to_a, now);
        if !a.tick().stepped() {
            stalled += 1;
        }
        a.send(&mut path.a_to_b, now);
        tick += 1;
    }
    let confirmed = a.session.confirmed_frame();
    assert_eq!(a.session.frame(), confirmed + 8, "exactly the window ahead");
    assert_eq!(
        a.last.unwrap().stall,
        Some(Stall::PredictionWindow { confirmed })
    );
    assert!(stalled >= 30, "stalled {stalled} of 40 ticks");
    assert_eq!(a.session.stats().stalls, stalled);
    let stuck = a.session.frame();

    // b returns; a resumes, and both still confirm the true digests.
    for _ in 0..200 {
        exchange(&mut a, &mut b, &mut path, tick);
        tick += 1;
    }
    assert!(a.session.frame() > stuck + 100);
    assert!(
        a.session.recommended_wait_frames() > 0,
        "a is far ahead of b and is told to wait"
    );
    assert_eq!(b.session.recommended_wait_frames(), 0);
    let both = a.session.confirmed_frame().min(b.session.confirmed_frame());
    let truth = reference(2, &[2, 2], both);
    for (frame, digest) in &truth {
        assert_eq!(a.digests.get(frame), Some(digest), "frame {frame}");
        assert_eq!(b.digests.get(frame), Some(digest), "frame {frame}");
    }
    assert_eq!(a.session.poll_desync(), None);
}

// ---- time sync --------------------------------------------------------

#[test]
fn the_peer_ahead_is_told_to_wait_and_waiting_closes_the_gap() {
    let mut a = Peer::new(config(2, &[0], 2, 8), 1);
    let mut b = Peer::new(config(2, &[1], 2, 8), 0);
    let link = LinkConfig {
        latency_us: 30_000,
        ..LinkConfig::PERFECT
    };
    let mut path = Path::symmetric(link, 8);
    // a starts six ticks before b.
    for tick in 0..6 {
        let now = tick * TICK_US;
        a.tick();
        a.send(&mut path.a_to_b, now);
    }
    for tick in 6..120 {
        exchange(&mut a, &mut b, &mut path, tick);
    }
    let gap = a.session.frame() - b.session.frame();
    assert!(gap >= 4, "a runs {gap} frames ahead");
    let advantage = a.session.frame_advantage(seat(1)).unwrap();
    assert!(
        (i64::from(advantage) - gap as i64).abs() <= 1,
        "estimated {advantage}, actual {gap}"
    );
    assert!(a.session.recommended_wait_frames() >= 2);
    assert_eq!(b.session.recommended_wait_frames(), 0);

    // The driver follows the advice: it re-reads it every 60 ticks and
    // skips that many steps, one per tick, still exchanging datagrams.
    let mut waiting = 0;
    for tick in 120..480 {
        let now = tick * TICK_US;
        if tick % 60 == 0 {
            waiting = a.session.recommended_wait_frames();
        }
        a.receive(&mut path.b_to_a, now);
        b.receive(&mut path.a_to_b, now);
        if waiting > 0 {
            waiting -= 1;
        } else {
            a.tick();
        }
        b.tick();
        a.send(&mut path.a_to_b, now);
        b.send(&mut path.b_to_a, now);
    }
    let gap = a.session.frame().abs_diff(b.session.frame());
    assert!(gap <= 1, "after waiting the gap is {gap}");
}

// ---- hostile input ----------------------------------------------------

/// A datagram from a to b that carries a run and a digest, and b as it
/// stood when the datagram was written.
fn live_datagram() -> (Vec<u8>, RollbackSession<State>) {
    let mut a = Peer::new(config(2, &[0], 3, 8), 1);
    let mut b = Peer::new(config(2, &[1], 3, 8), 0);
    let link = LinkConfig {
        latency_us: 40_000,
        ..LinkConfig::PERFECT
    };
    let mut path = Path::symmetric(link, 9);
    for tick in 0..40 {
        exchange(&mut a, &mut b, &mut path, tick);
    }
    let mut out = [0u8; MAX_PACKET_BYTES];
    let len = a.session.next_packet(seat(1), &mut out).unwrap();
    let datagram = out[..len].to_vec();
    let packet = read_packet(&datagram).unwrap();
    assert!(packet.count() >= 2, "the run is not empty");
    assert!(packet.digest().is_some(), "a digest rides along");
    (datagram, b.session)
}

/// Feeds `bytes` to a copy of `session`; a refusal must change nothing.
fn offer(session: &RollbackSession<State>, bytes: &[u8]) -> Result<(), PacketError> {
    let mut copy = session.clone();
    let before = copy.digest();
    let outcome = copy.receive_packet(bytes);
    if outcome.is_err() {
        assert_eq!(
            copy.digest(),
            before,
            "a refused datagram changed the session"
        );
    }
    outcome
}

#[test]
fn every_truncation_and_every_extension_is_refused() {
    let (datagram, receiver) = live_datagram();
    offer(&receiver, &datagram).expect("the intact datagram is accepted");
    for len in 0..datagram.len() {
        let cut = &datagram[..len];
        let refused = read_packet(cut).unwrap_err();
        assert!(refused.offset <= len, "{refused:?} at length {len}");
        assert!(matches!(offer(&receiver, cut), Err(PacketError::Decode(_))));
    }
    let mut longer = datagram.clone();
    longer.push(0);
    let refused = read_packet(&longer).unwrap_err();
    assert_eq!(refused.kind, DecodeErrorKind::TrailingBytes { count: 1 });
    assert_eq!(refused.offset, datagram.len());
}

#[test]
fn bit_flips_never_panic_and_fixed_header_fields_always_refuse() {
    let (datagram, receiver) = live_datagram();
    // Magic, version, flags, seats, width, session; count; reserved.
    let must_refuse =
        |byte: usize| byte < 16 || (40..42).contains(&byte) || (44..48).contains(&byte);
    for bit in 0..datagram.len() * 8 {
        let mut flipped = datagram.clone();
        flipped[bit / 8] ^= 1 << (bit % 8);
        let outcome = offer(&receiver, &flipped);
        if must_refuse(bit / 8) {
            assert!(outcome.is_err(), "flipping bit {bit} was accepted");
        }
    }
}

#[test]
fn random_bytes_and_random_mutations_never_panic() {
    let (datagram, receiver) = live_datagram();
    let mut rng = Rng::new(10);
    let mut buffer = vec![0u8; 300];
    for _ in 0..5_000 {
        let len = rng.below(300) as usize;
        rng.fill(&mut buffer[..len]);
        assert!(offer(&receiver, &buffer[..len]).is_err());
    }
    for _ in 0..5_000 {
        let mut mutated = datagram.clone();
        for _ in 0..=rng.below(4) {
            let at = rng.below(mutated.len() as u64) as usize;
            mutated[at] = rng.next_u64() as u8;
        }
        let _ = offer(&receiver, &mutated);
    }
}

/// A datagram spelled by hand, field by field.
#[derive(Clone)]
struct Raw {
    magic: [u8; 4],
    version: u8,
    flags: u8,
    seats: u8,
    width: u8,
    session: u64,
    frame: u64,
    ack: u64,
    start: u64,
    count: u16,
    reserved: [u8; 4],
    digest: Option<(u64, u64)>,
    run: Vec<u8>,
}

impl Raw {
    fn from_seat_zero() -> Self {
        Self {
            magic: *b"rnrb",
            version: 1,
            flags: 0,
            seats: 0b01,
            width: WIDTH,
            session: SESSION,
            frame: 0,
            ack: 0,
            start: 0,
            count: 0,
            reserved: [0; 4],
            digest: None,
            run: Vec::new(),
        }
    }

    fn with_run(mut self, start: u64, frames: &[[u8; 2]]) -> Self {
        self.start = start;
        self.count = frames.len() as u16;
        self.run = frames.iter().flatten().copied().collect();
        self
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.magic);
        let flags = self.flags | u8::from(self.digest.is_some());
        out.extend_from_slice(&[self.version, flags, self.seats, self.width]);
        for value in [self.session, self.frame, self.ack, self.start] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&0i16.to_le_bytes());
        out.extend_from_slice(&self.reserved);
        if let Some((frame, digest)) = self.digest {
            out.extend_from_slice(&frame.to_le_bytes());
            out.extend_from_slice(&digest.to_le_bytes());
        }
        out.extend_from_slice(&self.run);
        out
    }
}

fn fresh(players: u8, local: &[u8]) -> RollbackSession<State> {
    RollbackSession::new(config(players, local, 2, 8), State::default).unwrap()
}

fn decode_error(session: &RollbackSession<State>, raw: &Raw) -> (usize, &'static str) {
    match offer(session, &raw.bytes()) {
        Err(PacketError::Decode(error)) => (error.offset, error.field),
        other => panic!("expected a decode refusal, got {other:?}"),
    }
}

#[test]
fn out_of_range_fields_are_refused_by_name_and_offset() {
    let b = fresh(2, &[1]);
    let good = Raw::from_seat_zero();
    offer(&b, &good.bytes()).expect("a bare datagram is legal");

    let mut raw = good.clone();
    raw.magic = *b"rnrc";
    assert_eq!(decode_error(&b, &raw), (0, "magic"));
    raw = good.clone();
    raw.version = 2;
    assert_eq!(decode_error(&b, &raw), (4, "version"));
    raw = good.clone();
    raw.flags = 0b10;
    assert_eq!(decode_error(&b, &raw), (5, "flags"));
    raw = good.clone();
    raw.seats = 0;
    assert_eq!(decode_error(&b, &raw), (6, "seats"));
    for width in [0, 17] {
        raw = good.clone();
        raw.width = width;
        assert_eq!(decode_error(&b, &raw), (7, "input_bytes"));
    }
    raw = good.clone();
    raw.reserved = [0, 0, 1, 0];
    assert_eq!(decode_error(&b, &raw), (46, "reserved"));
    let ceiling = max_run_frames(1, WIDTH, false);
    raw = good
        .clone()
        .with_run(0, &vec![[0, 0]; usize::from(ceiling) + 1]);
    assert_eq!(decode_error(&b, &raw), (40, "count"));
    raw = good.clone().with_run(u64::MAX, &[[0, 0]]);
    assert_eq!(decode_error(&b, &raw), (32, "start"));
    let mut trailing = good.bytes();
    trailing.push(7);
    assert!(matches!(
        offer(&b, &trailing),
        Err(PacketError::Decode(error)) if error.field == "end"
    ));

    raw = good.clone();
    raw.session = SESSION ^ 1;
    assert!(matches!(
        offer(&b, &raw.bytes()),
        Err(PacketError::WrongSession { .. })
    ));
    raw = good.clone();
    raw.width = 3;
    assert!(matches!(
        offer(&b, &raw.bytes()),
        Err(PacketError::WrongWidth {
            expected: 2,
            found: 3
        })
    ));
    raw = good.clone();
    raw.seats = 0b100;
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::UnknownSeat { seat: seat(2) })
    );
    raw = good.clone();
    raw.seats = 0b11;
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::NotRemote { seat: seat(1) })
    );
    raw = good.clone();
    raw.ack = 3;
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::AckBeyondSent { ack: 3, sent: 2 })
    );
    raw = good.clone().with_run(5, &[[1, 1]]);
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::Gap {
            seat: seat(0),
            start: 5,
            expected: 0
        })
    );
    raw = good.clone();
    raw.digest = Some((15, 1));
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::DigestOffGrid { frame: 15 })
    );
    raw.digest = Some((0, 1));
    assert_eq!(
        offer(&b, &raw.bytes()),
        Err(PacketError::DigestOffGrid { frame: 0 })
    );
}

#[test]
fn contradictions_and_seat_changes_are_refused_and_repeats_are_not() {
    let mut b = fresh(2, &[1]);
    let first = Raw::from_seat_zero().with_run(0, &[[1, 1], [2, 2]]);
    b.receive_packet(&first.bytes()).unwrap();
    assert_eq!(b.confirmed_frame(), 2);
    let repeat = Raw::from_seat_zero().with_run(1, &[[2, 2], [3, 3]]);
    b.receive_packet(&repeat.bytes()).unwrap();
    assert_eq!(
        b.confirmed_frame(),
        2,
        "seat 1 has submitted nothing past its delay"
    );
    let liar = Raw::from_seat_zero().with_run(1, &[[9, 9]]);
    assert_eq!(
        offer(&b, &liar.bytes()),
        Err(PacketError::Contradiction {
            seat: seat(0),
            frame: 1
        })
    );
    let mut digest = Raw::from_seat_zero();
    digest.digest = Some((10, 5));
    b.receive_packet(&digest.bytes()).unwrap();
    b.receive_packet(&digest.bytes()).unwrap();
    digest.digest = Some((10, 6));
    assert_eq!(
        offer(&b, &digest.bytes()),
        Err(PacketError::DigestContradiction { frame: 10 })
    );

    // Two seats behind one peer: the pairing is pinned on first contact.
    let mut c = fresh(3, &[2]);
    let mut pair = Raw::from_seat_zero();
    pair.seats = 0b011;
    c.receive_packet(&pair.bytes()).unwrap();
    let mut split = Raw::from_seat_zero();
    split.seats = 0b010;
    assert_eq!(
        offer(&c, &split.bytes()),
        Err(PacketError::SeatsChanged { seat: seat(1) })
    );
    split.seats = 0b001;
    assert_eq!(
        offer(&c, &split.bytes()),
        Err(PacketError::SeatsChanged { seat: seat(0) })
    );
}

// ---- the local API ----------------------------------------------------

#[test]
fn local_misuse_is_refused() {
    let mut a = fresh(2, &[0]);
    let mut game = Game::default();
    assert_eq!(
        a.advance(&mut game),
        Err(RollbackError::MissingLocalInput {
            seat: seat(0),
            frame: 2
        })
    );
    assert_eq!(
        a.add_local_input(seat(1), &[0, 0]),
        Err(RollbackError::NotLocal { seat: seat(1) })
    );
    assert_eq!(
        a.add_local_input(seat(0), &[0]),
        Err(RollbackError::WrongWidth {
            found: 1,
            expected: 2
        })
    );
    assert_eq!(a.add_local_input(seat(0), &[1, 2]), Ok(2));
    assert_eq!(
        a.add_local_input(seat(0), &[1, 2]),
        Err(RollbackError::AlreadySubmitted {
            seat: seat(0),
            frame: 2
        })
    );
    assert!(a.advance(&mut game).unwrap().stepped());
    let mut out = [0u8; MAX_PACKET_BYTES];
    assert_eq!(
        a.next_packet(seat(0), &mut out),
        Err(RollbackError::NotRemote { seat: seat(0) })
    );
    assert!(matches!(
        a.next_packet(seat(1), &mut out[..10]),
        Err(RollbackError::Encode(_))
    ));
    // A buffer that holds the header but not the whole run gets a shorter
    // run, never a refusal.
    let short = a.next_packet(seat(1), &mut out[..50]).unwrap();
    assert_eq!(read_packet(&out[..short]).unwrap().count(), 1);
}

#[test]
fn configurations_out_of_range_are_refused() {
    let good = config(2, &[0], 2, 8);
    let cases = [
        (
            RollbackConfig { players: 0, ..good },
            RollbackConfigError::Players { players: 0 },
        ),
        (
            RollbackConfig { players: 9, ..good },
            RollbackConfigError::Players { players: 9 },
        ),
        (
            RollbackConfig {
                local: PeerSet::EMPTY,
                ..good
            },
            RollbackConfigError::NoLocalSeat,
        ),
        (
            RollbackConfig {
                local: seats(&[2]),
                ..good
            },
            RollbackConfigError::LocalSeatOutsideRoster { seat: seat(2) },
        ),
        (
            RollbackConfig {
                input_bytes: 17,
                ..good
            },
            RollbackConfigError::InputBytes { input_bytes: 17 },
        ),
        (
            RollbackConfig {
                input_delay: 33,
                ..good
            },
            RollbackConfigError::InputDelay { input_delay: 33 },
        ),
        (
            RollbackConfig {
                max_prediction: 65,
                ..good
            },
            RollbackConfigError::MaxPrediction { max_prediction: 65 },
        ),
        (
            RollbackConfig {
                digest_interval: 0,
                ..good
            },
            RollbackConfigError::DigestInterval,
        ),
        (
            RollbackConfig { session: 0, ..good },
            RollbackConfigError::Session,
        ),
    ];
    for (config, expected) in cases {
        assert_eq!(config.validate(), Err(expected));
        assert!(RollbackSession::new(config, State::default).is_err());
    }
    assert_eq!(good.validate(), Ok(()));
}

#[test]
fn invalid_frame_inputs_leave_the_confirmed_roster_unchanged() {
    let mut inputs = FrameInputs::new(2, 2).unwrap();
    assert_eq!(inputs.players(), 2);
    assert!(!inputs.set_input(seat(2), &[1, 2]));
    assert!(!inputs.set_input(seat(1), &[1]));
    assert_eq!(inputs.confirmed(), seats(&[0, 1]));
    assert_eq!(inputs.input(seat(1)), Some(&[0, 0][..]));
    assert_eq!(inputs.input(seat(2)), None);
    assert_eq!(inputs.status(seat(2)), None);
    assert!(inputs.set_input(seat(1), &[1, 2]));
    assert_eq!(inputs.input(seat(1)), Some(&[1, 2][..]));
    let session = fresh(2, &[1]);
    assert_eq!(session.frame_advantage(seat(1)), None);
    assert_eq!(session.last_confirmed_digest(), None);
}

#[test]
fn a_long_divergence_keeps_the_first_reports_and_counts_the_rest() {
    use renew_net::rollback::DESYNC_QUEUE;
    let mut a = Peer::new(config(2, &[0], 2, 8), 1);
    let mut b = Peer::new(config(2, &[1], 2, 8), 0);
    b.game.perturb_at = Some(25);
    let mut path = Path::symmetric(LinkConfig::PERFECT, 6);
    for tick in 0..250 {
        exchange(&mut a, &mut b, &mut path, tick);
    }
    let stats = a.session.stats();
    let last = a.session.last_confirmed_digest().unwrap();
    assert_eq!(a.session.confirmed_digest(last.frame), Some(last.digest));
    assert!(stats.desyncs_dropped > 0);
    let mut frames = Vec::new();
    while let Some(event) = a.session.poll_desync() {
        frames.push(event.frame);
    }
    assert_eq!(frames.len(), DESYNC_QUEUE);
    assert_eq!(frames[0], 30);
    assert!(frames.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(stats.desyncs_dropped + frames.len() as u64, stats.desyncs);
}

#[test]
fn an_input_beyond_the_window_does_not_replace_the_oldest() {
    use renew_net::rollback::INPUT_HISTORY;
    let mut s = RollbackSession::new(config(2, &[1], 0, 8), State::default).unwrap();
    for frame in 0..=INPUT_HISTORY {
        let input = Raw::from_seat_zero().with_run(frame, &[[7, 9]]);
        s.receive_packet(&input.bytes()).unwrap();
    }
    assert_eq!(s.stats().frames_beyond_window, 1);
    let bad = Raw::from_seat_zero().with_run(0, &[[9, 7]]);
    assert_eq!(
        s.receive_packet(&bad.bytes()),
        Err(PacketError::Contradiction {
            seat: seat(0),
            frame: 0
        })
    );
}

#[test]
fn errors_distinguish_rollback_settings_local_misuse_and_invalid_input() {
    use PacketError as Packet;
    use RollbackConfigError as Config;
    use RollbackError as Local;
    use renew_net::codec::{DecodeError, EncodeError};
    for (error, part) in [
        (Config::Players { players: 9 }, "9 players"),
        (Config::NoLocalSeat, "no local seat"),
        (Config::LocalSeatOutsideRoster { seat: seat(2) }, "seat 2"),
        (Config::InputBytes { input_bytes: 17 }, "width 17"),
        (Config::InputDelay { input_delay: 33 }, "delay 33"),
        (Config::MaxPrediction { max_prediction: 65 }, "window 65"),
        (Config::DigestInterval, "digest interval"),
        (Config::Session, "session id"),
    ] {
        assert!(error.to_string().contains(part));
    }
    let id = seat(2);
    for (error, part) in [
        (Local::NotLocal { seat: id }, "seat 2 is not local"),
        (Local::NotRemote { seat: id }, "seat 2 is not remote"),
        (
            Local::WrongWidth {
                found: 5,
                expected: 2,
            },
            "5 bytes",
        ),
        (
            Local::AlreadySubmitted { seat: id, frame: 7 },
            "already has an input for frame 7",
        ),
        (
            Local::MissingLocalInput { seat: id, frame: 7 },
            "no input for frame 7",
        ),
        (
            Local::StateUnavailable { frame: 7 },
            "no saved state for frame 7",
        ),
        (
            Local::Encode(EncodeError {
                needed: 10,
                available: 4,
            }),
            "needed 10",
        ),
    ] {
        assert!(error.to_string().contains(part));
    }
    for (error, part) in [
        (
            Packet::Decode(DecodeError::new(3, "run", DecodeErrorKind::NonZeroPadding)),
            "run at byte 3",
        ),
        (
            Packet::WrongSession {
                found: 1,
                expected: 2,
            },
            "0x1, expected 0x2",
        ),
        (
            Packet::WrongWidth {
                found: 1,
                expected: 2,
            },
            "width 1, expected 2",
        ),
        (
            Packet::UnknownSeat { seat: id },
            "seat 2 is not in the roster",
        ),
        (Packet::NotRemote { seat: id }, "seat 2 is played here"),
        (Packet::SeatsChanged { seat: id }, "seat 2 conflicts"),
        (
            Packet::AckBeyondSent { ack: 8, sent: 7 },
            "ack 8 is past the 7",
        ),
        (
            Packet::Gap {
                seat: id,
                start: 8,
                expected: 7,
            },
            "at 8, first missing frame is 7",
        ),
        (
            Packet::Contradiction { seat: id, frame: 7 },
            "frame 7 contradicts",
        ),
        (Packet::DigestOffGrid { frame: 7 }, "frame 7 is off"),
        (
            Packet::DigestContradiction { frame: 7 },
            "frame 7 contradicts",
        ),
    ] {
        assert!(error.to_string().contains(part));
    }
}

#[test]
fn a_local_match_has_no_remote_acknowledgements_to_wait_for() {
    let mut session = fresh(1, &[0]);
    let mut game = Game::default();
    for frame in 0..300 {
        session
            .add_local_input(seat(0), &script(seat(0), frame))
            .unwrap();
        assert!(session.advance(&mut game).unwrap().stepped());
    }
    assert_eq!(session.frame(), 300);
    assert_eq!(session.confirmed_frame(), 302, "two local inputs buffered");
    let last = session.last_confirmed_digest().unwrap();
    assert_eq!(last.frame, 300);
    assert_eq!(last.digest, game.digest());
}

#[test]
fn a_history_slot_does_not_compare_an_old_digest_to_an_unreported_frame() {
    use renew_net::rollback::DIGESTS_KEPT;
    let mut cfg = config(2, &[1], 0, 8);
    cfg.digest_interval = 1;
    let mut session = RollbackSession::new(cfg, State::default).unwrap();
    let mut game = Game::default();
    for frame in 0..=DIGESTS_KEPT {
        let mut raw = Raw::from_seat_zero().with_run(frame, &[[0, 0]]);
        if frame == 0 {
            raw.digest = Some((1, 0));
        }
        session.receive_packet(&raw.bytes()).unwrap();
        session.add_local_input(seat(1), &[0, 0]).unwrap();
        assert!(session.advance(&mut game).unwrap().stepped());
    }
    assert_eq!(
        session.last_confirmed_digest().unwrap().frame,
        DIGESTS_KEPT + 1
    );
    assert_eq!(session.stats().digests_compared, 1);
}
