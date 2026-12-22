//! Regression tests for defects found in review of the transport: a
//! stalled ordered channel, a stale fragment spliced into a new message,
//! spurious losses, a keepalive that never stops, a sequence ring that
//! forgets, and reassembly eviction that drops the wrong message.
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

use renew_net::transport::{
    ChannelConfig, ChannelKind, SequenceBuffer, Transport, TransportConfig,
};
use support::{LinkConfig, Path};

const TICK_US: u64 = 16_667;

/// M1: one lost packet must not stall a reliable-ordered channel (or the
/// connection) when the receive cap is well below the bandwidth-delay
/// product.
#[test]
fn one_lost_packet_does_not_stall_an_ordered_channel_under_a_small_receive_cap() {
    let mut config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered),
        ChannelConfig::new(ChannelKind::Unreliable),
    ]);
    config.max_message_bytes = 16 * 1024;
    config.max_receive_buffer_bytes = 48 * 1024;
    config.send_rate_bytes_per_sec = 1024 * 1024;
    config.validate().unwrap();
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let mut link = LinkConfig::PERFECT;
    link.latency_us = 50_000;
    let mut path = Path::symmetric(link, 1);
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let mut next = 0u32;
    let mut expected = 0u32;
    let mut dropped = false;
    let mut unreliable_late = 0;
    for tick in 0..600u32 {
        now += TICK_US;
        for packet in path.a_to_b.arrivals(now) {
            b.receive_packet(now, &packet).unwrap();
        }
        for packet in path.b_to_a.arrivals(now) {
            a.receive_packet(now, &packet).unwrap();
        }
        for _ in 0..17 {
            let mut m = vec![0u8; 1000];
            m[..4].copy_from_slice(&next.to_le_bytes());
            if a.send(0, &m, now).is_ok() {
                next += 1;
            }
        }
        a.send(1, &tick.to_le_bytes(), now).unwrap();
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            // The first packet carrying data is lost; nothing else is.
            if !dropped && len > 11 {
                dropped = true;
                continue;
            }
            path.a_to_b.send(now, &buf[..len]);
        }
        while let Some(m) = b.next_message() {
            if m.channel == 0 {
                let index = u32::from_le_bytes(m.payload[..4].try_into().unwrap());
                assert_eq!(index, expected, "in order");
                expected += 1;
            } else if tick > 540 {
                unreliable_late += 1;
            }
        }
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            path.b_to_a.send(now, &buf[..len]);
        }
    }
    println!(
        "48 KiB receive cap, 1 MiB/s, 50 ms one way, first data packet lost: {expected} of {next} ordered messages delivered, {} packets deferred",
        b.stats().packets_deferred
    );
    assert!(expected > next * 9 / 10, "stalled at {expected} of {next}");
    assert!(unreliable_late > 30, "the unreliable channel kept flowing");
}

/// M2: on an `Unreliable` channel, a partial message must never be
/// completed by a different message that reuses its 16-bit id after the
/// id wraps.
#[test]
fn a_stale_partial_is_never_spliced_into_a_message_after_the_id_wraps() {
    let mut config =
        TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable).with_max_queued(64)]);
    config.send_rate_bytes_per_sec = 0;
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let mut data_packets = 0u64;
    let mut delivered = 0u64;
    let total = 70_000u32;
    let mut id = 0u32;
    while id < total {
        now += 1000;
        for _ in 0..8 {
            if id < total {
                // Every four bytes of message `id` spell its whole id.
                let m: Vec<u8> = (0..375).flat_map(|_| id.to_le_bytes()).collect();
                a.send(0, &m, now).unwrap();
                id += 1;
            }
        }
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            if len > 11 {
                data_packets += 1;
                // Message 5's second fragment is the twelfth data packet.
                if data_packets == 12 {
                    continue;
                }
            }
            b.receive_packet(now, &buf[..len]).unwrap();
        }
        while let Some(m) = b.next_message() {
            let first = &m.payload[..4];
            assert!(
                m.payload.chunks(4).all(|word| word == first),
                "message {} was delivered with bytes from another message",
                u32::from_le_bytes(m.payload[..4].try_into().unwrap())
            );
            delivered += 1;
        }
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            a.receive_packet(now, &buf[..len]).unwrap();
        }
    }
    assert_eq!(delivered, u64::from(total) - 1, "only message 5 is missing");
    assert_eq!(
        b.stats().receive_buffer_bytes,
        0,
        "no stale partial is held"
    );
}

/// M3: a perfect link must produce no losses and no resends, however
/// fast the sender goes.
#[test]
fn a_perfect_link_resends_nothing_even_unthrottled() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.send_rate_bytes_per_sec = 0;
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let mut delivered = 0u64;
    let payload = [3u8; 500];
    for _ in 0..300 {
        now += TICK_US;
        for _ in 0..100 {
            let _ = a.send(0, &payload, now);
        }
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            b.receive_packet(now, &buf[..len]).unwrap();
        }
        while b.next_message().is_some() {
            delivered += 1;
        }
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            a.receive_packet(now, &buf[..len]).unwrap();
        }
    }
    let stats = a.stats();
    println!(
        "perfect link, unthrottled: {} packets, {delivered} messages, {} declared lost, {} chunks resent, loss estimate {} ppm",
        stats.packets_sent, stats.packets_lost, stats.chunks_resent, stats.loss_ppm
    );
    assert!(delivered > 15_000);
    assert_eq!(stats.packets_lost, 0);
    assert_eq!(stats.chunks_resent, 0);
    assert_eq!(stats.loss_ppm, 0);
}

/// M3: reordering by jitter is not loss.
#[test]
fn jitter_and_reordering_without_loss_cause_almost_no_resends() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.send_rate_bytes_per_sec = 1_000_000;
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let link = LinkConfig {
        latency_us: 50_000,
        jitter_us: 20_000,
        loss_ppm: 0,
        duplicate_ppm: 0,
        reorder_ppm: 50_000,
    };
    let mut path = Path::symmetric(link, 3);
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let payload = [5u8; 700];
    for _ in 0..600 {
        now += TICK_US;
        for packet in path.a_to_b.arrivals(now) {
            b.receive_packet(now, &packet).unwrap();
        }
        for packet in path.b_to_a.arrivals(now) {
            a.receive_packet(now, &packet).unwrap();
        }
        for _ in 0..30 {
            let _ = a.send(0, &payload, now);
        }
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            path.a_to_b.send(now, &buf[..len]);
        }
        while b.next_message().is_some() {}
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            path.b_to_a.send(now, &buf[..len]);
        }
    }
    let stats = a.stats();
    println!(
        "no loss, 50 ms + 0-20 ms, 5% held back 50 ms, 1 MB/s: {} packets, {} declared lost, {} chunks resent, loss estimate {} ppm",
        stats.packets_sent, stats.packets_lost, stats.chunks_resent, stats.loss_ppm
    );
    assert!(
        stats.chunks_resent * 100 < stats.packets_sent,
        "more than 1% resent on a lossless link"
    );
    assert!(
        stats.loss_ppm < 10_000,
        "loss estimate {} ppm on a lossless link",
        stats.loss_ppm
    );
}

/// m1: a zero keepalive interval disables keepalives instead of making
/// `next_packet` produce packets forever.
#[test]
fn a_zero_keepalive_interval_does_not_loop_forever() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.keepalive_interval_us = 0;
    config.validate().unwrap();
    let mut a = Transport::new(config).unwrap();
    let mut buf = vec![0u8; 1500];
    let mut produced = 0;
    for _ in 0..100 {
        if a.next_packet(1000, &mut buf).unwrap().is_none() {
            break;
        }
        produced += 1;
    }
    assert!(produced <= 1, "{produced} packets with nothing to say");
    let mut produced_later = 0;
    for _ in 0..100 {
        if a.next_packet(10_000_000, &mut buf).unwrap().is_none() {
            break;
        }
        produced_later += 1;
    }
    assert_eq!(produced_later, 0, "keepalives are disabled");
}

/// m4: a sequence ring whose capacity does not divide 65 536 must not
/// let a late insert evict the newest entry.
#[test]
fn a_sequence_ring_of_any_capacity_survives_the_wrap() {
    let mut ring: SequenceBuffer<u32> = SequenceBuffer::new(1000);
    for s in 64_990u16..=65_535 {
        *ring.insert(s).unwrap() = u32::from(s);
    }
    *ring.insert(0).unwrap() = 70_000;
    if let Some(entry) = ring.insert(65_000) {
        *entry = 65_000;
    }
    assert_eq!(ring.get(0), Some(&70_000), "the newest entry survived");
    assert!(ring.contains(65_000) || ring.is_stale(65_000));
}

/// Builds a raw transport packet with no acknowledgements and the given
/// chunks: `(id, fragment, count, payload)` on channel 0.
fn packet(sequence: u16, chunks: &[(u16, u16, u16, &[u8])]) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&sequence.to_le_bytes());
    p.extend_from_slice(&[0u8; 9]);
    for (id, fragment, count, payload) in chunks {
        p.push(0);
        p.push(1);
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&fragment.to_le_bytes());
        p.extend_from_slice(&count.to_le_bytes());
        p.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        p.extend_from_slice(payload);
    }
    p
}

/// m5: when every reassembly slot is busy, a straggler older than every
/// held partial is dropped; it must not evict a newer partial.
#[test]
fn a_straggler_older_than_every_partial_does_not_evict_one() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
    config.fragment_bytes = 16;
    config.max_message_bytes = 64;
    let mut b = Transport::new(config).unwrap();
    let first = [1u8; 16];
    // Four partial messages, 10 to 13, each missing its last fragment.
    for (seq, id) in (0u16..).zip(10u16..14) {
        b.receive_packet(0, &packet(seq, &[(id, 0, 2, &first)]))
            .unwrap();
    }
    // A straggler from message 5, older than all of them.
    b.receive_packet(0, &packet(4, &[(5, 0, 2, &first)]))
        .unwrap();
    // Message 10's last fragment completes it.
    b.receive_packet(0, &packet(5, &[(10, 1, 2, &[2u8; 3])]))
        .unwrap();
    let m = b.next_message().expect("message 10 survived the straggler");
    assert_eq!(m.payload.len(), 19);
}

/// M3: a two-way flood on a perfect link, where both ends send more
/// packets per exchange than one acknowledgement reaches, declares nothing
/// lost: neither data nor the extra acknowledgement packets.
#[test]
fn a_two_way_flood_on_a_perfect_link_declares_nothing_lost() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.send_rate_bytes_per_sec = 0;
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let payload = [1u8; 400];
    for _ in 0..200 {
        now += TICK_US;
        for _ in 0..120 {
            let _ = a.send(0, &payload, now);
            let _ = b.send(0, &payload, now);
        }
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            b.receive_packet(now, &buf[..len]).unwrap();
        }
        while b.next_message().is_some() {}
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            a.receive_packet(now, &buf[..len]).unwrap();
        }
        while a.next_message().is_some() {}
    }
    for end in [a.stats(), b.stats()] {
        assert_eq!(
            (end.packets_lost, end.chunks_resent, end.loss_ppm),
            (0, 0, 0)
        );
    }
}

/// M3: on a lossy, jittery, reordering path the declared loss and the
/// estimate stay close to what the path actually dropped.
#[test]
fn declared_loss_tracks_real_loss_on_a_reordering_path() {
    let mut config = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    config.send_rate_bytes_per_sec = 1_000_000;
    let mut a = Transport::new(config.clone()).unwrap();
    let mut b = Transport::new(config).unwrap();
    let link = LinkConfig {
        latency_us: 40_000,
        jitter_us: 20_000,
        loss_ppm: 150_000,
        duplicate_ppm: 0,
        reorder_ppm: 50_000,
    };
    let mut path = Path::symmetric(link, 21);
    let mut buf = vec![0u8; 1500];
    let mut now = 0u64;
    let payload = [5u8; 700];
    for _ in 0..1200 {
        now += TICK_US;
        for packet in path.a_to_b.arrivals(now) {
            b.receive_packet(now, &packet).unwrap();
        }
        for packet in path.b_to_a.arrivals(now) {
            a.receive_packet(now, &packet).unwrap();
        }
        for _ in 0..30 {
            let _ = a.send(0, &payload, now);
        }
        while let Some(len) = a.next_packet(now, &mut buf).unwrap() {
            path.a_to_b.send(now, &buf[..len]);
        }
        while b.next_message().is_some() {}
        while let Some(len) = b.next_packet(now, &mut buf).unwrap() {
            path.b_to_a.send(now, &buf[..len]);
        }
    }
    let stats = a.stats();
    let dropped = path.a_to_b.stats.dropped as f64 / path.a_to_b.stats.sent as f64;
    let declared = stats.packets_lost as f64 / stats.packets_sent as f64;
    println!(
        "15% loss, 40 ms + 0-20 ms, 5% held back, 1 MB/s: {:.1}% dropped, {:.1}% declared lost, estimate {:.1}%, {} spurious, {} chunks resent of {} packets",
        dropped * 100.0,
        declared * 100.0,
        f64::from(stats.loss_ppm) / 1e4,
        stats.packets_spurious,
        stats.chunks_resent,
        stats.packets_sent
    );
    assert!(
        (declared - dropped).abs() < 0.04,
        "declared {declared} against {dropped}"
    );
    assert!((f64::from(stats.loss_ppm) / 1e6 - dropped).abs() < 0.06);
}
