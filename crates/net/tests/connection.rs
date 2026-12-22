//! Connections over a simulated network: the challenge handshake, version
//! and layout refusals, spoofing and replay, timeouts, keepalives, clean
//! disconnects, and amplification.
//!
//! Run with `--nocapture` to see the measured figures.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "test fixtures: a failed fixture is the report, and the arithmetic is on small known values"
)]

mod support;

use renew_net::Endpoint;
use renew_net::connection::{
    Client, ClientConfig, ClientEvent, ClientState, ConnectionError, DenyReason, DisconnectReason,
    HANDSHAKE_BYTES, Server, ServerConfig, ServerEvent,
};
use renew_net::transport::{ChannelConfig, ChannelKind, TransportConfig};
use support::{LinkConfig, Path, Rng};

const TICK_US: u64 = 16_667;
const PROTOCOL: u64 = 0x7e57_0001;
const SERVER: Endpoint = [10; 18];

fn transport() -> TransportConfig {
    TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered),
        ChannelConfig::new(ChannelKind::Unreliable),
    ])
}

fn address(n: u8) -> Endpoint {
    let mut a = [0u8; 18];
    a[0] = 192;
    a[15] = n;
    a[16] = 0x1f;
    a
}

struct Peer {
    client: Client,
    address: Endpoint,
    path: Path,
    /// When false the client is stalled: it neither sends nor reads.
    alive: bool,
}

struct World {
    server: Server,
    peers: Vec<Peer>,
    now: u64,
    buf: Vec<u8>,
    server_events: Vec<ServerEvent>,
}

impl World {
    fn new(config: ServerConfig) -> Self {
        Self {
            server: Server::new(config).unwrap(),
            peers: Vec::new(),
            now: 0,
            buf: vec![0; 1500],
            server_events: Vec::new(),
        }
    }

    fn add(&mut self, config: ClientConfig, n: u8, link: LinkConfig, seed: u64) -> usize {
        let address = address(n);
        let client = Client::new(
            config,
            SERVER,
            0x1234_0000 + u64::from(n) + (seed << 8),
            self.now,
        )
        .unwrap();
        self.peers.push(Peer {
            client,
            address,
            path: Path::symmetric(link, seed),
            alive: true,
        });
        self.peers.len() - 1
    }

    fn tick(&mut self) {
        self.now += TICK_US;
        let now = self.now;
        for peer in &mut self.peers {
            for packet in peer.path.a_to_b.arrivals(now) {
                let _ = self.server.receive(now, peer.address, &packet);
            }
        }
        self.server.update(now);
        while let Some(out) = self.server.next_outgoing(now, &mut self.buf).unwrap() {
            if let Some(peer) = self.peers.iter_mut().find(|p| p.address == out.to) {
                peer.path.b_to_a.send(now, &self.buf[..out.len]);
            }
        }
        while let Some(event) = self.server.poll_event() {
            self.server_events.push(event);
        }
        for peer in &mut self.peers {
            let arrivals = peer.path.b_to_a.arrivals(now);
            if !peer.alive {
                continue;
            }
            for packet in arrivals {
                let _ = peer.client.receive(now, SERVER, &packet);
            }
            peer.client.update(now);
            while let Some(len) = peer.client.next_outgoing(now, &mut self.buf).unwrap() {
                peer.path.a_to_b.send(now, &self.buf[..len]);
            }
        }
    }

    fn run_until(&mut self, limit_ticks: u32, mut done: impl FnMut(&mut Self) -> bool) -> u32 {
        for tick in 0..limit_ticks {
            if done(self) {
                return tick;
            }
            self.tick();
        }
        panic!("condition not reached in {limit_ticks} ticks");
    }
}

fn server_config() -> ServerConfig {
    ServerConfig::new(PROTOCOL, 3, [7; 16], transport())
}

fn client_config() -> ClientConfig {
    ClientConfig::new(PROTOCOL, 3, transport())
}

fn connected(peer: &Peer) -> bool {
    matches!(peer.client.state(), ClientState::Connected { .. })
}

#[test]
fn clients_connect_and_exchange_messages_over_a_lossy_path() {
    let mut world = World::new(server_config());
    let mut times = Vec::new();
    for n in 0..8u8 {
        world.add(
            client_config(),
            n,
            LinkConfig::lossy(40, 10, 15),
            u64::from(n) + 1,
        );
    }
    let ticks = world.run_until(600, |w| {
        for (i, peer) in w.peers.iter().enumerate() {
            if connected(peer) && times.len() <= i {
                times.push(w.now);
            }
        }
        w.peers.iter().all(connected)
    });
    let ids: Vec<_> = world.server.clients().collect();
    assert_eq!(ids.len(), 8);
    let worst = times.iter().max().copied().unwrap_or(0);
    println!(
        "8 clients, 15% loss, 40-50 ms one way: all connected after {ticks} ticks (slowest {:.0} ms)",
        worst as f64 / 1000.0
    );

    // Each client sends 50 reliable messages; the server echoes them back.
    for i in 0..50u32 {
        for peer in &mut world.peers {
            peer.client.send(0, &i.to_le_bytes(), world.now).unwrap();
        }
    }
    let mut echoed = [0u32; 8];
    world.run_until(2000, |w| {
        for id in w.server.clients().collect::<Vec<_>>() {
            while let Some(m) = w.server.next_message(id) {
                let bytes = m.payload.to_vec();
                w.server.send(id, 0, &bytes, w.now).unwrap();
            }
        }
        for (k, peer) in w.peers.iter_mut().enumerate() {
            while let Some(m) = peer.client.next_message() {
                let value = u32::from_le_bytes(m.payload.try_into().unwrap());
                assert_eq!(value, echoed[k], "in order");
                echoed[k] += 1;
            }
        }
        echoed.iter().all(|&n| n == 50)
    });
    let connected_events = world
        .server_events
        .iter()
        .filter(|e| matches!(e, ServerEvent::Connected { .. }))
        .count();
    assert_eq!(connected_events, 8, "each client connected exactly once");
}

#[test]
fn version_and_layout_mismatches_are_refused_by_name() {
    let mut world = World::new(server_config());
    let mut old = client_config();
    old.version = 2;
    world.add(old, 1, LinkConfig::PERFECT, 1);
    let mut other_layout = client_config();
    other_layout.transport =
        TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableUnordered)]);
    world.add(other_layout, 2, LinkConfig::PERFECT, 2);
    world.run_until(100, |w| {
        w.peers
            .iter()
            .all(|p| matches!(p.client.state(), ClientState::Disconnected(_)))
    });
    assert_eq!(
        world.peers[0].client.state(),
        ClientState::Disconnected(DisconnectReason::Denied(DenyReason::VersionMismatch {
            server_version: 3
        }))
    );
    assert_eq!(
        world.peers[1].client.state(),
        ClientState::Disconnected(DisconnectReason::Denied(DenyReason::LayoutMismatch))
    );
    assert_eq!(world.server.clients().count(), 0);
}

#[test]
fn a_foreign_protocol_is_ignored_silently() {
    let mut server = Server::new(server_config()).unwrap();
    let mut config = client_config();
    config.protocol_id = 0xdead;
    let mut client = Client::new(config, SERVER, 5, 0).unwrap();
    let mut buf = [0u8; 1500];
    let len = client.next_outgoing(0, &mut buf).unwrap().unwrap();
    assert_eq!(len, HANDSHAKE_BYTES);
    assert_eq!(
        server.receive(0, address(1), &buf[..len]),
        Err(ConnectionError::WrongProtocol { found: 0xdead })
    );
    assert!(
        server.next_outgoing(0, &mut buf).unwrap().is_none(),
        "no reply at all"
    );
}

/// Drives one client's handshake by hand up to the response it would
/// send, returning that response's bytes.
fn response_from(server: &mut Server, from: Endpoint, nonce: u64, now: u64) -> Vec<u8> {
    let mut client = Client::new(client_config(), SERVER, nonce, now).unwrap();
    let mut buf = [0u8; 1500];
    let len = client.next_outgoing(now, &mut buf).unwrap().unwrap();
    server.receive(now, from, &buf[..len]).unwrap();
    let reply = server.next_outgoing(now, &mut buf).unwrap().unwrap();
    assert_eq!(reply.to, from);
    client.receive(now, SERVER, &buf[..reply.len]).unwrap();
    let len = client.next_outgoing(now, &mut buf).unwrap().unwrap();
    buf[..len].to_vec()
}

#[test]
fn spoofed_and_replayed_responses_claim_nothing() {
    let mut server = Server::new(server_config()).unwrap();
    let mut buf = [0u8; 1500];
    // A genuine response from address 1, replayed from address 2.
    let response = response_from(&mut server, address(1), 99, 0);
    assert_eq!(
        server.receive(1, address(2), &response),
        Err(ConnectionError::InvalidToken)
    );
    // A forged token.
    let mut forged = response.clone();
    forged[41] ^= 0x40;
    assert_eq!(
        server.receive(1, address(1), &forged),
        Err(ConnectionError::InvalidToken)
    );
    // A response naming another nonce than the challenge was for.
    let mut renonced = response.clone();
    renonced[21] ^= 1;
    assert_eq!(
        server.receive(1, address(1), &renonced),
        Err(ConnectionError::InvalidToken)
    );
    assert_eq!(server.clients().count(), 0, "no slot was claimed");
    assert!(server.next_outgoing(1, &mut buf).unwrap().is_none());
    // The genuine one from the right address connects.
    server.receive(1, address(1), &response).unwrap();
    assert_eq!(server.clients().count(), 1);
    // Repeating it (a lost accept) repeats the accept, not the slot.
    server.receive(2, address(1), &response).unwrap();
    assert_eq!(server.clients().count(), 1);
    let first = server.next_outgoing(2, &mut buf).unwrap().unwrap();
    let accept1 = buf[..first.len].to_vec();
    let second = server.next_outgoing(2, &mut buf).unwrap().unwrap();
    assert_eq!(accept1, &buf[..second.len], "the same accept, same key");
}

#[test]
fn an_expired_token_is_refused_and_the_client_starts_over() {
    let mut config = server_config();
    config.challenge_lifetime_us = 1_000_000;
    let mut server = Server::new(config).unwrap();
    let response = response_from(&mut server, address(1), 5, 0);
    assert_eq!(
        server.receive(2_000_000, address(1), &response),
        Err(ConnectionError::ExpiredToken)
    );
    assert_eq!(server.clients().count(), 0);

    // End to end: the client is told, requests again, and gets in.
    let mut config = server_config();
    config.challenge_lifetime_us = 1_000_000;
    let mut server = Server::new(config).unwrap();
    let mut client = Client::new(client_config(), SERVER, 6, 0).unwrap();
    let mut buf = [0u8; 1500];
    let mut exchange =
        |client: &mut Client, server: &mut Server, now: u64| -> Result<(), ConnectionError> {
            let len = client.next_outgoing(now, &mut buf).unwrap().unwrap();
            let result = server.receive(now, address(1), &buf[..len]);
            while let Some(out) = server.next_outgoing(now, &mut buf).unwrap() {
                client.receive(now, SERVER, &buf[..out.len]).unwrap();
            }
            result
        };
    exchange(&mut client, &mut server, 0).unwrap(); // request, challenge
    // The response is held up in the network for two seconds.
    assert_eq!(
        exchange(&mut client, &mut server, 2_000_000),
        Err(ConnectionError::ExpiredToken)
    );
    assert_eq!(client.state(), ClientState::Connecting);
    exchange(&mut client, &mut server, 2_000_001).unwrap(); // a fresh request
    exchange(&mut client, &mut server, 2_000_002).unwrap(); // a fresh response
    assert!(matches!(client.state(), ClientState::Connected { .. }));
    assert_eq!(server.clients().count(), 1);
}

#[test]
fn a_full_server_denies_and_a_secret_rotation_keeps_pending_handshakes() {
    let mut config = server_config();
    config.max_clients = 2;
    let mut world = World::new(config);
    for n in 0..3 {
        world.add(client_config(), n, LinkConfig::PERFECT, u64::from(n) + 1);
        world.run_until(100, |w| {
            !matches!(
                w.peers[usize::from(n)].client.state(),
                ClientState::Connecting
            )
        });
    }
    assert!(connected(&world.peers[0]) && connected(&world.peers[1]));
    assert_eq!(
        world.peers[2].client.state(),
        ClientState::Disconnected(DisconnectReason::Denied(DenyReason::ServerFull))
    );

    let mut server = Server::new(server_config()).unwrap();
    let response = response_from(&mut server, address(4), 77, 0);
    server.rotate_secret([9; 16], 10);
    server.receive(20, address(4), &response).unwrap();
    assert_eq!(
        server.clients().count(),
        1,
        "minted before the rotation, still honoured"
    );
}

#[test]
fn silence_times_out_and_keepalives_prevent_it() {
    let mut config = server_config();
    config.timeout_us = 2_000_000;
    let mut world = World::new(config);
    let mut client = client_config();
    client.timeout_us = 2_000_000;
    world.add(client.clone(), 1, LinkConfig::lossy(30, 5, 10), 1);
    world.add(client, 2, LinkConfig::lossy(30, 5, 10), 2);
    world.run_until(300, |w| w.peers.iter().all(connected));
    // Ten idle seconds: no application traffic at all.
    for _ in 0..600 {
        world.tick();
    }
    assert!(
        world.peers.iter().all(connected),
        "keepalives held both connections"
    );
    assert_eq!(world.server.clients().count(), 2);
    // One client freezes: the server notices within the timeout.
    world.peers[1].alive = false;
    let start = world.now;
    world.run_until(400, |w| w.server.clients().count() == 1);
    let elapsed = world.now - start;
    assert!(world.server_events.iter().any(|e| matches!(
        e,
        ServerEvent::Disconnected {
            reason: DisconnectReason::TimedOut,
            ..
        }
    )));
    assert!(
        (2_000_000..2_200_000).contains(&elapsed),
        "timed out after {elapsed} us"
    );
    // And the stalled client, resumed much later, times out on its side.
    for _ in 0..200 {
        world.tick();
    }
    world.peers[1].alive = true;
    world.tick();
    assert_eq!(
        world.peers[1].client.state(),
        ClientState::Disconnected(DisconnectReason::TimedOut)
    );
}

#[test]
fn clean_disconnects_reach_the_other_side() {
    let mut world = World::new(server_config());
    world.add(client_config(), 1, LinkConfig::lossy(20, 5, 20), 1);
    world.add(client_config(), 2, LinkConfig::lossy(20, 5, 20), 2);
    world.run_until(300, |w| w.peers.iter().all(connected));
    world.peers[0].client.disconnect(42);
    let ids: Vec<_> = world.server.clients().collect();
    let other = ids
        .into_iter()
        .find(|id| world.server.address(*id) == Some(address(2)))
        .unwrap();
    // The server flushes reliable data before closing.
    for i in 0..20u32 {
        world
            .server
            .send(other, 0, &i.to_le_bytes(), world.now)
            .unwrap();
    }
    world
        .server
        .disconnect_after_flush(other, 7, 5_000_000, world.now);
    let mut got = 0;
    world.run_until(600, |w| {
        while w.peers[1].client.next_message().is_some() {
            got += 1;
        }
        w.peers
            .iter()
            .all(|p| matches!(p.client.state(), ClientState::Disconnected(_)))
            && w.server.clients().count() == 0
    });
    assert_eq!(got, 20, "every reliable message arrived before the goodbye");
    assert_eq!(
        world.peers[0].client.state(),
        ClientState::Disconnected(DisconnectReason::Local(42))
    );
    assert_eq!(
        world.peers[1].client.state(),
        ClientState::Disconnected(DisconnectReason::Remote(7))
    );
    assert!(world.server_events.iter().any(|e| matches!(
        e,
        ServerEvent::Disconnected {
            reason: DisconnectReason::Remote(42),
            ..
        }
    )));
    let mut events = Vec::new();
    while let Some(e) = world.peers[1].client.poll_event() {
        events.push(e);
    }
    assert_eq!(
        events.last(),
        Some(&ClientEvent::Disconnected(DisconnectReason::Remote(7)))
    );
}

#[test]
fn a_restarted_client_replaces_its_old_connection() {
    let mut world = World::new(server_config());
    world.add(client_config(), 1, LinkConfig::PERFECT, 1);
    world.run_until(100, |w| connected(&w.peers[0]));
    let old = world.server.clients().next().unwrap();
    // Same address, new process, new nonce.
    world.peers[0].client = Client::new(client_config(), SERVER, 0xfeed, world.now).unwrap();
    world.run_until(100, |w| connected(&w.peers[0]));
    let new = world.server.clients().next().unwrap();
    assert_ne!(old, new);
    assert!(world.server.address(old).is_none(), "the old id is stale");
    assert!(world.server_events.iter().any(|e| matches!(
        e,
        ServerEvent::Disconnected {
            reason: DisconnectReason::Replaced,
            ..
        }
    )));
}

#[test]
fn the_server_never_amplifies_and_survives_garbage() {
    let mut server = Server::new(server_config()).unwrap();
    let mut rng = Rng::new(0xa11);
    let mut buf = [0u8; 1500];
    let mut sent_out = 0usize;
    let mut sent_in = 0usize;
    // A flood of genuine-looking requests from forged addresses.
    for n in 0..2000u32 {
        let mut from = [0u8; 18];
        rng.fill(&mut from);
        let mut client = Client::new(client_config(), SERVER, u64::from(n), 0).unwrap();
        let len = client.next_outgoing(0, &mut buf).unwrap().unwrap();
        sent_in += len;
        server.receive(0, from, &buf[..len]).unwrap();
        while let Some(out) = server.next_outgoing(0, &mut buf).unwrap() {
            sent_out += out.len;
        }
    }
    let stats = server.stats();
    println!(
        "2000 forged requests: {sent_in} bytes in, {sent_out} bytes out ({:.3}x), {} slots claimed",
        sent_out as f64 / sent_in as f64,
        server.clients().count()
    );
    assert!(sent_out < sent_in / 8);
    assert_eq!(stats.handshake_bytes_out as usize, sent_out);
    assert_eq!(server.clients().count(), 0);

    // Garbage and truncations, to both ends.
    let mut client = Client::new(client_config(), SERVER, 1, 0).unwrap();
    let response = response_from(&mut server, address(3), 3, 0);
    for cut in 0..response.len() {
        assert!(server.receive(0, address(3), &response[..cut]).is_err());
    }
    for _ in 0..20_000 {
        let len = rng.below(400) as usize;
        let mut junk = vec![0u8; len];
        rng.fill(&mut junk);
        if let Some(first) = junk.first_mut() {
            *first = 0xC0 + (rng.below(9) as u8);
        }
        let _ = server.receive(0, address(5), &junk);
        let _ = client.receive(0, SERVER, &junk);
    }
    assert_eq!(server.clients().count(), 0);
    assert!(matches!(client.state(), ClientState::Connecting));
}

#[test]
fn data_with_the_wrong_session_key_is_refused() {
    let mut world = World::new(server_config());
    world.add(client_config(), 1, LinkConfig::PERFECT, 1);
    world.run_until(100, |w| connected(&w.peers[0]));
    let mut packet = vec![0xC6u8];
    packet.extend_from_slice(&0u64.to_le_bytes());
    packet.extend_from_slice(&[0u8; 11]);
    assert_eq!(
        world.server.receive(world.now, address(1), &packet),
        Err(ConnectionError::WrongSessionKey)
    );
    assert_eq!(
        world.server.receive(world.now, address(9), &packet),
        Err(ConnectionError::UnknownSender)
    );
    assert_eq!(world.server.clients().count(), 1);
}

/// m3: a copy of a response delivered after its connection closed must
/// not bring the connection back.
#[test]
fn a_replayed_response_does_not_resurrect_a_closed_connection() {
    let mut server = Server::new(server_config()).unwrap();
    let mut buf = [0u8; 1500];
    let response = response_from(&mut server, address(1), 41, 0);
    server.receive(1, address(1), &response).unwrap();
    let id = server.clients().next().unwrap();
    server.disconnect(id, 9);
    while server.next_outgoing(2, &mut buf).unwrap().is_some() {}
    while server.poll_event().is_some() {}
    assert_eq!(server.clients().count(), 0);
    // The same response, two seconds later: inside the token's lifetime.
    assert_eq!(
        server.receive(2_000_000, address(1), &response),
        Err(ConnectionError::Replayed)
    );
    assert_eq!(server.clients().count(), 0);
    assert!(server.poll_event().is_none(), "no phantom connection");
}

/// M6: with approval required, a handshake only claims a slot once the
/// application approves the payload the client sent, so addresses alone
/// cannot exhaust the server.
#[test]
fn approval_keeps_unapproved_addresses_out_of_the_slots() {
    let mut config = server_config();
    config.max_clients = 4;
    config.require_approval = true;
    let mut world = World::new(config);
    for n in 0..8u8 {
        let mut attacker = client_config();
        attacker.connect_payload = b"no ticket".to_vec();
        world.add(attacker, n, LinkConfig::PERFECT, u64::from(n) + 1);
    }
    let mut legit = client_config();
    legit.connect_payload = b"ticket-ok".to_vec();
    world.add(legit, 50, LinkConfig::PERFECT, 99);
    let mut approvals = 0;
    world.run_until(300, |w| {
        for event in w.server_events.drain(..) {
            if let ServerEvent::ApprovalRequested { request, .. } = event {
                approvals += 1;
                if w.server.connect_payload(request) == Some(&b"ticket-ok"[..]) {
                    w.server.approve(request, w.now).unwrap();
                } else {
                    w.server.reject(request, 77);
                }
            }
        }
        w.peers
            .iter()
            .all(|p| !matches!(p.client.state(), ClientState::Connecting))
    });
    assert_eq!(approvals, 9);
    assert!(matches!(
        world.peers[8].client.state(),
        ClientState::Connected { .. }
    ));
    for peer in &world.peers[..8] {
        assert_eq!(
            peer.client.state(),
            ClientState::Disconnected(DisconnectReason::Denied(DenyReason::Rejected { code: 77 }))
        );
    }
    assert_eq!(world.server.clients().count(), 1);
}

#[test]
fn handshake_refusals_do_not_advance_the_client() {
    use renew_net::connection::{ClientConfigError, MAX_CONNECT_PAYLOAD};
    use renew_net::transport::TransportConfigError;
    let mut cfg = client_config();
    cfg.connect_payload = vec![0; MAX_CONNECT_PAYLOAD + 1];
    let e = Client::new(cfg, SERVER, 1, 0).unwrap_err();
    assert!(matches!(e, ClientConfigError::PayloadTooLarge { .. }));
    assert!(e.to_string().contains("connect payload"));
    let invalid = TransportConfigError::FragmentBytes;
    assert_eq!(
        ClientConfigError::Transport(invalid).to_string(),
        invalid.to_string()
    );
    let mut c = Client::new(client_config(), SERVER, 1, 0).unwrap();
    assert!(format!("{c:?}").contains("Requesting"));
    assert_eq!(
        c.send(0, b"wait", 0).unwrap_err().to_string(),
        "not connected"
    );
    assert_eq!(
        c.receive(0, address(2), &[]),
        Err(ConnectionError::NotFromServer)
    );
    let mut deny = [0; 14];
    deny[0] = 0xc5;
    deny[1] = 1;
    deny[9] = 5;
    deny[11] = 1;
    let e = c.receive(1, SERVER, &deny).unwrap_err();
    assert!(e.to_string().contains("deny detail"));
    deny[9] = 99;
    assert!(
        c.receive(2, SERVER, &deny)
            .unwrap_err()
            .to_string()
            .contains("deny reason")
    );
    assert_eq!(c.state(), ClientState::Connecting);
    c.update(u64::MAX);
    assert_eq!(
        c.state(),
        ClientState::Disconnected(DisconnectReason::HandshakeTimedOut)
    );
    let mut early = Client::new(client_config(), SERVER, 2, 0).unwrap();
    early.disconnect(7);
    early.disconnect(8);
    assert_eq!(
        early.state(),
        ClientState::Disconnected(DisconnectReason::Local(7))
    );
}

#[test]
fn an_accept_retry_is_idempotent_and_stale_handles_cannot_disconnect() {
    let mut server = Server::new(server_config()).unwrap();
    assert!(format!("{server:?}").contains("protocol_id"));
    let mut c = Client::new(client_config(), SERVER, 4, 0).unwrap();
    let response = response_from(&mut server, address(1), 4, 0);
    server.receive(1, address(1), &response).unwrap();
    let id = server.clients().next().unwrap();
    assert_eq!(id.index(), 0);
    let mut packet = [0; 1500];
    let accept = server.next_outgoing(2, &mut packet).unwrap().unwrap();
    for _ in 0..2 {
        c.receive(2, SERVER, &packet[..accept.len]).unwrap();
    }
    assert!(matches!(
        c.poll_event(),
        Some(ClientEvent::Connected { index: 0 })
    ));
    assert!(c.poll_event().is_none());
    assert_eq!(server.client_stats(id).unwrap().packets_received, 0);
    assert_eq!(c.stats().packets_received, 0);
    packet[0] = 0xc6;
    packet[1..9].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(
        c.receive(3, SERVER, &packet[..9]),
        Err(ConnectionError::WrongSessionKey)
    );
    assert_eq!(
        c.send(254, b"test", 3).unwrap_err().to_string(),
        "no channel 254"
    );
    server.disconnect(id, 5);
    server.disconnect_after_flush(id, 6, 0, 3);
    server.disconnect(id, 7);
    assert!(server.client_stats(id).is_none());
    assert!(matches!(
        server.poll_event(),
        Some(ServerEvent::Connected { .. })
    ));
    assert!(matches!(
        server.poll_event(),
        Some(ServerEvent::Disconnected {
            reason: DisconnectReason::Local(5),
            ..
        })
    ));
    assert!(server.poll_event().is_none());
}

#[test]
fn connection_errors_explain_which_peer_or_message_was_refused() {
    use ConnectionError as Error;
    for (error, clue) in [
        (Error::WrongProtocol { found: 123 }, "0x7b"),
        (Error::InvalidToken, "address"),
        (Error::ExpiredToken, "expired"),
        (Error::UnknownSender, "no connection"),
        (Error::WrongSessionKey, "session key"),
        (Error::Unexpected { tag: 0xab }, "0xab"),
        (Error::NotFromServer, "server"),
        (Error::Replayed, "closed"),
    ] {
        assert!(error.to_string().contains(clue));
    }
}

#[test]
fn pending_approvals_expire_and_rejected_retries_get_the_same_answer() {
    let mut cfg = server_config();
    cfg.require_approval = true;
    cfg.max_clients = 1;
    let expires = cfg.challenge_lifetime_us + 1;
    let mut server = Server::new(cfg).unwrap();
    let response = response_from(&mut server, address(1), 1, 0);
    for _ in 0..2 {
        server.receive(1, address(1), &response).unwrap();
    }
    let Some(ServerEvent::ApprovalRequested { request, .. }) = server.poll_event() else {
        panic!("missing request")
    };
    assert!(server.poll_event().is_none());
    server.update(expires);
    assert!(
        server
            .approve(request, expires)
            .unwrap_err()
            .to_string()
            .contains("no such")
    );
    server.reject(request, 3);
    let mut buf = [0; 1500];
    assert!(server.next_outgoing(expires, &mut buf).unwrap().is_none());

    // Overflow the bounded recent-history ring, retaining each latest denial.
    for nonce in 2..20 {
        let response = response_from(&mut server, address(1), nonce, expires);
        server.receive(expires, address(1), &response).unwrap();
        let Some(ServerEvent::ApprovalRequested { request, .. }) = server.poll_event() else {
            panic!("missing request")
        };
        server.reject(request, 17);
        server.receive(expires, address(1), &response).unwrap();
        let len = server
            .next_outgoing(expires, &mut buf)
            .unwrap()
            .unwrap()
            .len;
        let first = buf[..len].to_vec();
        let len = server
            .next_outgoing(expires, &mut buf)
            .unwrap()
            .unwrap()
            .len;
        assert_eq!(&buf[..len], first);
        assert!(server.poll_event().is_none());
    }
    assert_eq!(server.clients().count(), 0);
}

#[test]
fn approval_cannot_overcommit_the_last_slot() {
    let mut cfg = server_config();
    cfg.max_clients = 1;
    cfg.require_approval = true;
    let mut server = Server::new(cfg).unwrap();
    let first = response_from(&mut server, address(1), 1, 0);
    let second = response_from(&mut server, address(2), 2, 0);
    server.receive(1, address(1), &first).unwrap();
    let Some(ServerEvent::ApprovalRequested { request, .. }) = server.poll_event() else {
        panic!("first")
    };
    let id = server.approve(request, 1).unwrap();
    assert!(matches!(
        server.poll_event(),
        Some(ServerEvent::Connected { .. })
    ));
    server.receive(2, address(2), &second).unwrap();
    let Some(ServerEvent::ApprovalRequested { request, .. }) = server.poll_event() else {
        panic!("second")
    };
    assert!(
        server
            .approve(request, 2)
            .unwrap_err()
            .to_string()
            .contains("slot")
    );
    assert_eq!(server.address(id), Some(address(1)));
}

#[test]
fn handshake_reply_backpressure_is_bounded_and_counted() {
    let mut server = Server::new(server_config()).unwrap();
    let mut client = Client::new(client_config(), SERVER, 1, 0).unwrap();
    let mut buf = [0; 1500];
    let len = client.next_outgoing(0, &mut buf).unwrap().unwrap();
    for _ in 0..300 {
        server.receive(0, address(1), &buf[..len]).unwrap();
    }
    let mut emitted = 0u64;
    while server.next_outgoing(1, &mut buf).unwrap().is_some() {
        emitted += 1;
    }
    assert!(emitted > 0 && emitted < 300);
    assert_eq!(server.stats().replies_dropped, 300 - emitted);
}

#[test]
fn a_short_hello_buffer_does_not_consume_a_retry() {
    let mut client = Client::new(client_config(), SERVER, 1, 0).unwrap();
    let error = client.next_outgoing(0, &mut []).unwrap_err();
    assert_eq!(error.available, 0);
    assert_eq!(
        client.next_outgoing(0, &mut [0; HANDSHAKE_BYTES]).unwrap(),
        Some(HANDSHAKE_BYTES)
    );
}
