//! The reliability layer over a simulated network: delivery guarantees
//! under loss, duplication, reordering and jitter, fragmentation, the send
//! budget and its priorities, round-trip estimation, and refusal of
//! hostile packets.
//!
//! Run with `--nocapture` to see the measured figures.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "test fixtures: a failed fixture is the report, and the arithmetic is on small known values"
)]

mod support;

use renew_net::transport::{ChannelConfig, ChannelKind, PacketOutcome, Transport, TransportConfig};
use support::{LinkConfig, Path, Rng};

const TICK_US: u64 = 16_667;

struct Pair {
    a: Transport,
    b: Transport,
    path: Path,
    now: u64,
    buf: Vec<u8>,
}

impl Pair {
    fn new(config: TransportConfig, link: LinkConfig, seed: u64) -> Self {
        Self {
            a: Transport::new(config.clone()).unwrap(),
            b: Transport::new(config).unwrap(),
            path: Path::symmetric(link, seed),
            now: 0,
            buf: vec![0; 1500],
        }
    }

    /// One tick: both ends read what arrived, then send what they may.
    fn tick(&mut self) {
        self.now += TICK_US;
        for packet in self.path.a_to_b.arrivals(self.now) {
            self.b.receive_packet(self.now, &packet).unwrap();
        }
        for packet in self.path.b_to_a.arrivals(self.now) {
            self.a.receive_packet(self.now, &packet).unwrap();
        }
        while let Some(len) = self.a.next_packet(self.now, &mut self.buf).unwrap() {
            self.path.a_to_b.send(self.now, &self.buf[..len]);
        }
        while let Some(len) = self.b.next_packet(self.now, &mut self.buf).unwrap() {
            self.path.b_to_a.send(self.now, &self.buf[..len]);
        }
    }
}

fn message(index: u32, rng: &mut Rng) -> Vec<u8> {
    // Mostly small, sometimes several fragments long.
    let len = if rng.below(20) == 0 {
        1024 + rng.below(6000) as usize
    } else {
        4 + rng.below(200) as usize
    };
    let mut bytes = vec![0u8; len];
    rng.fill(&mut bytes);
    bytes[..4].copy_from_slice(&index.to_le_bytes());
    bytes
}

fn index_of(payload: &[u8]) -> u32 {
    u32::from_le_bytes(payload[..4].try_into().unwrap())
}

#[test]
fn reliable_ordered_survives_twenty_percent_loss() {
    let config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    let link = LinkConfig::lossy(50, 10, 20);
    let mut pair = Pair::new(config, link, 0x0dd5);
    let mut rng = Rng::new(7);
    let total = 2000u32;
    let mut sent = Vec::new();
    let mut next = 0u32;
    let mut received = Vec::new();
    let mut ticks = 0u64;
    while received.len() < total as usize {
        // Offer up to five messages a tick, as long as the window allows.
        for _ in 0..5 {
            if next < total {
                let m = message(next, &mut rng);
                if pair.a.send(0, &m, pair.now).is_ok() {
                    sent.push(m);
                    next += 1;
                }
            }
        }
        pair.tick();
        while let Some(m) = pair.b.next_message() {
            assert_eq!(m.channel, 0);
            received.push(m.payload.to_vec());
        }
        ticks += 1;
        assert!(ticks < 20_000, "stream stalled at {}", received.len());
    }
    assert_eq!(received, sent, "every message, once, in order, intact");
    let a = pair.a.stats();
    let link = pair.path.a_to_b.stats;
    let payload: usize = sent.iter().map(Vec::len).sum();
    println!(
        "reliable ordered, 20% loss, 50 ms +0-10 ms one way: {total} messages ({payload} bytes) in {:.2} s; \
         {} packets ({} dropped by the link), {} chunks resent, wire bytes / payload = {:.2}, \
         rtt {} us, rtt variation {} us, estimated loss {:.1}%",
        ticks as f64 * TICK_US as f64 / 1e6,
        a.packets_sent,
        link.dropped,
        a.chunks_resent,
        a.bytes_sent as f64 / payload as f64,
        a.rtt_us,
        a.rtt_variation_us,
        f64::from(a.loss_ppm) / 1e4,
    );
    assert!(a.chunks_resent > 0);
    let actual = link.dropped as f64 / a.packets_sent as f64 * 1e6;
    assert!(
        (f64::from(a.loss_ppm) - actual).abs() < 50_000.0,
        "loss estimate {} ppm against {actual:.0} ppm actually dropped",
        a.loss_ppm
    );
}

#[test]
fn reliable_unordered_delivers_each_message_exactly_once() {
    let config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableUnordered)]);
    let mut pair = Pair::new(config, LinkConfig::lossy(30, 20, 20), 0xbeef);
    let mut rng = Rng::new(9);
    let total = 1000u32;
    let mut next = 0;
    let mut seen = vec![0u32; total as usize];
    let mut out_of_order = 0;
    let mut last = None;
    let mut delivered = 0;
    for _ in 0..20_000 {
        for _ in 0..4 {
            if next < total && pair.a.send(0, &message(next, &mut rng), pair.now).is_ok() {
                next += 1;
            }
        }
        pair.tick();
        while let Some(m) = pair.b.next_message() {
            let i = index_of(m.payload);
            seen[i as usize] += 1;
            if last.is_some_and(|l| i < l) {
                out_of_order += 1;
            }
            last = Some(i);
            delivered += 1;
        }
        if delivered == total {
            break;
        }
    }
    assert!(seen.iter().all(|&n| n == 1), "exactly once");
    println!(
        "reliable unordered, 20% loss: {out_of_order} of {total} delivered ahead of an earlier one"
    );
    assert!(
        out_of_order > 0,
        "unordered delivery should not wait for gaps"
    );
}

#[test]
fn unreliable_sequenced_only_moves_forward_and_unreliable_never_duplicates() {
    let config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::UnreliableSequenced),
        ChannelConfig::new(ChannelKind::Unreliable),
    ]);
    let mut link = LinkConfig::lossy(40, 30, 10);
    link.duplicate_ppm = 100_000;
    link.reorder_ppm = 100_000;
    let mut pair = Pair::new(config, link, 0x5e9);
    let mut rng = Rng::new(3);
    let mut newest = None;
    let mut sequenced = 0;
    let mut seen = vec![0u32; 600];
    for i in 0..600u32 {
        pair.a.send(0, &message(i, &mut rng), pair.now).unwrap();
        pair.a.send(1, &i.to_le_bytes(), pair.now).unwrap();
        pair.tick();
        while let Some(m) = pair.b.next_message() {
            let i = index_of(m.payload);
            if m.channel == 0 {
                assert!(newest.is_none_or(|n| i > n), "sequenced went backwards");
                newest = Some(i);
                sequenced += 1;
            } else {
                seen[i as usize] += 1;
            }
        }
    }
    for _ in 0..30 {
        pair.tick();
        while let Some(m) = pair.b.next_message() {
            if m.channel == 1 {
                seen[index_of(m.payload) as usize] += 1;
            }
        }
    }
    let unreliable = seen.iter().filter(|&&n| n == 1).count();
    assert!(seen.iter().all(|&n| n <= 1), "never duplicated");
    println!(
        "10% loss, 10% duplication, 10% reordering: sequenced delivered {sequenced}/600, unreliable {unreliable}/600, \
         link duplicated {}",
        pair.path.a_to_b.stats.duplicated
    );
    assert!(unreliable > 480 && sequenced > 400);
}

#[test]
fn a_large_message_is_fragmented_and_reassembled() {
    let mut config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered),
        ChannelConfig::new(ChannelKind::Unreliable),
    ]);
    config.send_rate_bytes_per_sec = 0;
    let mut pair = Pair::new(config, LinkConfig::lossy(25, 5, 10), 0xf4a6);
    let mut rng = Rng::new(11);
    let mut big = vec![0u8; 200 * 1024 + 17];
    rng.fill(&mut big);
    pair.a.send(0, &big, 0).unwrap();
    let mut small = vec![0u8; 3000];
    rng.fill(&mut small);
    let mut got_big = None;
    let mut got_small = 0;
    let mut ticks = 0u32;
    while got_big.is_none() {
        if ticks.is_multiple_of(10) {
            pair.a.send(1, &small, pair.now).unwrap();
        }
        pair.tick();
        ticks += 1;
        while let Some(m) = pair.b.next_message() {
            if m.channel == 0 {
                got_big = Some(m.payload.to_vec());
            } else {
                assert_eq!(m.payload, &small[..]);
                got_small += 1;
            }
        }
        assert!(ticks < 2000);
    }
    assert_eq!(got_big.unwrap(), big);
    // About a tenth of 201 fragments is lost; resends should be of that
    // order, not several times the message.
    assert!(
        pair.a.stats().chunks_resent < 100,
        "{} chunks resent",
        pair.a.stats().chunks_resent
    );
    println!(
        "200 KiB reliable message, 10% loss: {} ticks, {} chunks resent; {got_small} of {} three-fragment unreliable messages whole",
        ticks,
        pair.a.stats().chunks_resent,
        ticks.div_ceil(10)
    );
    assert!(got_small > 0);
}

#[test]
fn the_send_budget_holds_and_priorities_share_it() {
    let mut config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::Unreliable).with_priority(0),
        ChannelConfig::new(ChannelKind::Unreliable)
            .with_priority(1)
            .with_weight(3)
            .with_max_queued(1024),
        ChannelConfig::new(ChannelKind::Unreliable)
            .with_priority(1)
            .with_weight(1)
            .with_max_queued(1024),
    ]);
    config.send_rate_bytes_per_sec = 32 * 1024;
    config.send_burst_bytes = 4 * 1024;
    let mut pair = Pair::new(config, LinkConfig::PERFECT, 1);
    let ticks = 300u64; // five seconds
    let chunk = [0u8; 200];
    for _ in 0..ticks {
        // Channel 0 asks for a little; 1 and 2 ask for far more than the budget.
        pair.a.send(0, &chunk[..100], pair.now).unwrap();
        for _ in 0..10 {
            pair.a.send(1, &chunk, pair.now).unwrap();
            pair.a.send(2, &chunk, pair.now).unwrap();
        }
        pair.tick();
        while pair.b.next_message().is_some() {}
    }
    let stats = pair.a.stats();
    let seconds = ticks as f64 * TICK_US as f64 / 1e6;
    let rate = stats.bytes_sent as f64 / seconds;
    let (c0, c1, c2) = (
        pair.a.channel_bytes_sent(0),
        pair.a.channel_bytes_sent(1),
        pair.a.channel_bytes_sent(2),
    );
    println!(
        "budget 32768 B/s: sent {rate:.0} B/s; high priority {c0} B, weight 3 {c1} B, weight 1 {c2} B (ratio {:.2}); dropped {}",
        c1 as f64 / c2 as f64,
        stats.unreliable_dropped
    );
    assert!(
        rate < 32.0 * 1024.0 * 1.1 + 4096.0 / seconds,
        "over budget: {rate}"
    );
    assert!(
        rate > 32.0 * 1024.0 * 0.85,
        "under-using the budget: {rate}"
    );
    // The high-priority channel got everything it asked for.
    assert!(c0 >= (ticks - 2) * 106);
    let ratio = c1 as f64 / c2 as f64;
    assert!((2.5..3.5).contains(&ratio), "weighted share {ratio}");
}

#[test]
fn round_trip_estimate_tracks_the_path() {
    let config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    let mut link = LinkConfig::PERFECT;
    link.latency_us = 60_000;
    link.jitter_us = 20_000;
    let mut pair = Pair::new(config, link, 5);
    for i in 0..600u32 {
        pair.a.send(0, &i.to_le_bytes(), pair.now).unwrap();
        pair.b.send(0, &i.to_le_bytes(), pair.now).unwrap();
        pair.tick();
        while pair.a.next_message().is_some() {}
        while pair.b.next_message().is_some() {}
    }
    let stats = pair.a.stats();
    println!(
        "60 ms + 0-20 ms one way: rtt {} us, variation {} us, min {} us, rto {} us",
        stats.rtt_us, stats.rtt_variation_us, stats.min_rtt_us, stats.rto_us
    );
    // True round trip: 120 ms plus two jitters (mean 20 ms), and the
    // remote's acknowledgement delay is subtracted.
    assert!(
        (120_000..170_000).contains(&stats.rtt_us),
        "{}",
        stats.rtt_us
    );
    assert!(stats.min_rtt_us >= 120_000);
    assert!(stats.rtt_variation_us > 1000 && stats.rtt_variation_us < 30_000);
}

#[test]
fn a_receiver_that_does_not_drain_defers_rather_than_growing() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.max_message_bytes = 16 * 1024;
    config.max_receive_buffer_bytes = 32 * 1024;
    config.send_rate_bytes_per_sec = 0;
    let mut pair = Pair::new(config, LinkConfig::PERFECT, 2);
    let payload = vec![7u8; 4000];
    let mut queued = 0;
    for _ in 0..40 {
        while queued < 100 && pair.a.send(0, &payload, pair.now).is_ok() {
            queued += 1;
        }
        pair.tick();
    }
    let held = pair.b.stats().receive_buffer_bytes;
    assert!(held <= 32 * 1024, "held {held}");
    assert!(pair.b.stats().packets_deferred > 0);
    let mut drained = 0;
    for _ in 0..400 {
        pair.tick();
        while let Some(m) = pair.b.next_message() {
            assert_eq!(m.payload, &payload[..]);
            drained += 1;
        }
    }
    assert_eq!(drained, queued);
}

#[test]
fn hostile_packets_are_refused_without_effect() {
    let config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered),
        ChannelConfig::new(ChannelKind::Unreliable),
    ]);
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let mut buf = [0u8; 1500];
    a.send(0, b"hello", 0).unwrap();
    a.send(1, &[9u8; 3000], 0).unwrap();
    let mut packets = Vec::new();
    while let Some(len) = a.next_packet(0, &mut buf).unwrap() {
        packets.push(buf[..len].to_vec());
    }
    let mut rng = Rng::new(0xbad);
    let mut refused = 0;
    for packet in &packets {
        for cut in 0..packet.len() {
            let mut fresh = Transport::new(b.config().clone()).unwrap();
            if fresh.receive_packet(0, &packet[..cut]).is_err() {
                refused += 1;
            }
        }
        for _ in 0..2000 {
            let mut mutated = packet.clone();
            let at = rng.below(mutated.len() as u64) as usize;
            mutated[at] ^= 1 << rng.below(8);
            let mut fresh = Transport::new(b.config().clone()).unwrap();
            let _ = fresh.receive_packet(0, &mutated);
            while fresh.next_message().is_some() {}
        }
        for _ in 0..2000 {
            let len = rng.below(1300) as usize;
            let mut junk = vec![0u8; len];
            rng.fill(&mut junk);
            let _ = b.receive_packet(0, &junk);
        }
    }
    assert!(refused > 0);
    // A chunk naming a channel that does not exist.
    let mut bad = packets[0].clone();
    bad.truncate(11);
    bad.extend_from_slice(&[5, 0, 0, 0, 1, 0, 42]);
    let mut fresh = Transport::new(b.config().clone()).unwrap();
    let err = fresh.receive_packet(0, &bad).unwrap_err();
    assert_eq!((err.field, err.offset), ("channel", 11));
    // The genuine packets still work on a fresh receiver.
    let mut fresh = Transport::new(b.config().clone()).unwrap();
    for packet in &packets {
        assert_eq!(
            fresh.receive_packet(0, packet).unwrap(),
            PacketOutcome::Accepted
        );
        assert_eq!(
            fresh.receive_packet(0, packet).unwrap(),
            PacketOutcome::Duplicate
        );
    }
    assert_eq!(fresh.next_message().unwrap().payload, b"hello");
    assert_eq!(fresh.next_message().unwrap().payload, &[9u8; 3000][..]);
}

#[test]
fn transport_refuses_unsound_limits_and_names_the_setting() {
    let base = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    for (cfg, clue) in [
        (TransportConfig::new(&[]), "channels"),
        (
            TransportConfig {
                fragment_bytes: 0,
                ..base.clone()
            },
            "fragment size",
        ),
        (
            TransportConfig {
                max_packet_bytes: 1,
                ..base.clone()
            },
            "cannot carry",
        ),
        (
            TransportConfig {
                max_message_bytes: usize::MAX,
                ..base.clone()
            },
            "fragment ceiling",
        ),
        (
            TransportConfig {
                max_receive_buffer_bytes: 0,
                ..base.clone()
            },
            "receive buffer",
        ),
        (
            TransportConfig {
                min_rto_us: 0,
                ..base.clone()
            },
            "timeout bounds",
        ),
        (
            TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable).with_weight(0)]),
            "channel 0",
        ),
    ] {
        assert!(cfg.validate().unwrap_err().to_string().contains(clue));
    }
    let mut cfg =
        TransportConfig::new(
            &[ChannelConfig::new(ChannelKind::ReliableOrdered).with_max_queued(1)],
        );
    cfg.max_message_bytes = 2;
    assert_eq!(cfg.max_claim(), 2);
    let mut t = Transport::new(cfg).unwrap();
    assert!(
        t.send(0, b"bad", 0)
            .unwrap_err()
            .to_string()
            .contains("2-byte ceiling")
    );
    t.send(0, b"ok", 0).unwrap();
    assert_eq!(
        t.send(0, b"no", 0).unwrap_err().to_string(),
        "channel 0 is full"
    );
}

#[test]
fn expiry_is_strict_and_a_short_output_buffer_consumes_nothing() {
    let cfg = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::UnreliableSequenced).with_time_to_live_us(10)
    ]);
    assert_ne!(
        cfg.layout_digest(),
        TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]).layout_digest()
    );
    let mut tx = Transport::new(cfg.clone()).unwrap();
    let mut rx = Transport::new(cfg).unwrap();
    assert!(format!("{tx:?}").contains("channels: 1"));
    tx.set_send_rate(0);
    assert_eq!(tx.config().send_rate_bytes_per_sec, 0);
    tx.send(0, b"old", 1).unwrap();
    tx.send(0, b"current", 2).unwrap();
    assert_eq!(tx.next_packet(12, &mut [0; 2]).unwrap_err().available, 2);
    assert_eq!(tx.last_send_us(), None);
    assert_eq!(tx.queued_unreliable(), 2);
    let mut buf = [0; 1500];
    let len = tx.next_packet(12, &mut buf).unwrap().unwrap();
    assert_eq!(tx.last_send_us(), Some(12));
    assert_eq!(tx.queued_unreliable(), 0);
    assert_eq!(tx.stats().unreliable_dropped, 1);
    rx.receive_packet(30, &buf[..len]).unwrap();
    assert_eq!(rx.last_receive_us(), Some(30));
    assert_eq!(rx.next_message().unwrap().payload, b"current");
    assert!(rx.next_message().is_none());
}

#[test]
fn a_packet_older_than_the_receive_window_is_stale() {
    let cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
    let mut t = Transport::new(cfg).unwrap();
    let mut bytes = [0; 11];
    bytes[..2].copy_from_slice(&2000u16.to_le_bytes());
    assert_eq!(t.receive_packet(1, &bytes), Ok(PacketOutcome::Accepted));
    assert_eq!(t.receive_packet(2, &[0; 11]), Ok(PacketOutcome::Stale));
    assert_eq!(t.stats().packets_stale, 1);
    assert_eq!(t.last_receive_us(), Some(1));
}

#[test]
fn a_packet_splits_a_burst_that_exceeds_its_reliable_ack_capacity() {
    let cfg = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered).with_max_queued(256)
    ]);
    let mut tx = Transport::new(cfg.clone()).unwrap();
    let mut rx = Transport::new(cfg).unwrap();
    for i in 0u8..150 {
        tx.send(0, &[i], 1).unwrap();
    }
    let mut bytes = [0; 1500];
    let mut count = 0;
    while let Some(len) = tx.next_packet(2, &mut bytes).unwrap() {
        rx.receive_packet(3, &bytes[..len]).unwrap();
        count += 1;
    }
    assert_eq!(count, 2);
    for i in 0u8..150 {
        assert_eq!(rx.next_message().unwrap().payload, &[i]);
    }
    assert!(rx.next_message().is_none());
}
