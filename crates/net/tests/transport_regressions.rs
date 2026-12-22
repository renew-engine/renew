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

#[test]
fn the_fragment_count_must_agree_even_within_one_packet() {
    for kind in [ChannelKind::ReliableOrdered, ChannelKind::Unreliable] {
        let mut cfg = TransportConfig::new(&[ChannelConfig::new(kind)]);
        cfg.fragment_bytes = 4;
        cfg.max_message_bytes = 12;
        let mut receiver = Transport::new(cfg).unwrap();
        let bad = packet(1, &[(0, 0, 2, b"abcd"), (0, 2, 3, b"x")]);
        assert_eq!(
            receiver.receive_packet(0, &bad).unwrap_err().field,
            "fragment count"
        );
        assert_eq!(receiver.stats().receive_buffer_bytes, 0);
        let first = packet(1, &[(0, 0, 2, b"abcd")]);
        receiver.receive_packet(1, &first).unwrap();
        let wrong = packet(2, &[(0, 2, 3, b"x")]);
        assert_eq!(
            receiver.receive_packet(2, &wrong).unwrap_err().field,
            "fragment count"
        );
        let tail = packet(2, &[(0, 1, 2, b"e")]);
        receiver.receive_packet(3, &tail).unwrap();
        assert_eq!(receiver.next_message().unwrap().payload, b"abcde");
    }
}

#[test]
fn an_expired_partial_does_not_constrain_a_new_message_with_the_same_id() {
    let mut cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
    cfg.fragment_bytes = 4;
    cfg.max_message_bytes = 12;
    let mut receiver = Transport::new(cfg).unwrap();
    receiver
        .receive_packet(0, &packet(0, &[(0, 0, 2, b"old!")]))
        .unwrap();
    receiver
        .receive_packet(
            6_000_000,
            &packet(1, &[(0, 0, 3, b"new!"), (0, 1, 3, b"data")]),
        )
        .unwrap();
    assert_eq!(receiver.stats().receive_buffer_bytes, 12);
    receiver
        .receive_packet(6_000_001, &packet(2, &[(0, 2, 3, b".")]))
        .unwrap();
    assert_eq!(receiver.next_message().unwrap().payload, b"new!data.");
}

#[test]
fn a_repeated_fragment_is_counted_once_even_in_one_datagram() {
    let mut cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    cfg.fragment_bytes = 4;
    cfg.max_message_bytes = 12;
    let mut receiver = Transport::new(cfg).unwrap();
    receiver
        .receive_packet(0, &packet(0, &[(0, 0, 2, b"abcd"), (0, 0, 2, b"abcd")]))
        .unwrap();
    assert!(receiver.next_message().is_none());
    receiver
        .receive_packet(1, &packet(1, &[(0, 1, 2, b"!")]))
        .unwrap();
    assert_eq!(receiver.next_message().unwrap().payload, b"abcd!");
}

#[test]
fn a_deferred_packet_still_completes_the_reliable_base() {
    use renew_net::transport::PacketOutcome;
    let mut cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    cfg.fragment_bytes = 4;
    cfg.max_message_bytes = 8;
    cfg.max_receive_buffer_bytes = 16;
    let mut receiver = Transport::new(cfg).unwrap();
    receiver
        .receive_packet(0, &packet(0, &[(0, 0, 2, b"abcd")]))
        .unwrap();
    let burst = packet(
        1,
        &[(0, 1, 2, b"!"), (2, 0, 2, b"late"), (3, 0, 2, b"full")],
    );
    assert_eq!(
        receiver.receive_packet(1, &burst),
        Ok(PacketOutcome::Deferred)
    );
    assert_eq!(receiver.next_message().unwrap().payload, b"abcd!");
    assert!(receiver.next_message().is_none());
    // Retry carries a different group, with two base fragments.
    let retry = packet(
        2,
        &[(1, 0, 2, b"next"), (1, 1, 2, b"!"), (4, 0, 2, b"more")],
    );
    assert_eq!(
        receiver.receive_packet(2, &retry),
        Ok(PacketOutcome::Deferred)
    );
    assert_eq!(receiver.next_message().unwrap().payload, b"next!");
    assert!(receiver.next_message().is_none());
}

#[test]
fn removing_a_ring_entry_does_not_forget_a_newer_occupant() {
    let mut ring = SequenceBuffer::<u16>::new(2);
    *ring.insert(1).unwrap() = 21;
    ring.remove(1);
    assert_eq!(ring.get(1), None);
    assert_eq!(ring.get_mut(1), None);
    *ring.insert(3).unwrap() = 23;
    ring.remove(1);
    assert_eq!(ring.get(3), Some(&23));
    assert_eq!(ring.newest(), Some(3));
}

#[test]
fn an_unfragmented_chunk_cannot_finish_a_fragmented_message_in_the_same_packet() {
    let mut cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    cfg.fragment_bytes = 4;
    cfg.max_message_bytes = 12;
    let mut rx = Transport::new(cfg).unwrap();
    let mut bad = packet(0, &[(0, 0, 2, b"abcd")]);
    let offset = bad.len();
    bad.extend_from_slice(&[0, 0, 0, 0, 1, 0, 9]);
    let err = rx.receive_packet(0, &bad).unwrap_err();
    assert_eq!(err.field, "fragment count");
    assert_eq!(err.offset, offset);
    assert_eq!(rx.stats().receive_buffer_bytes, 0);
}

#[test]
fn duplicate_reliable_chunks_do_not_resurrect_a_delivered_message() {
    let cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::ReliableOrdered)]);
    let mut rx = Transport::new(cfg).unwrap();
    let mut duplicate = packet(0, &[]);
    for _ in 0..2 {
        duplicate.extend_from_slice(&[0, 0, 0, 0, 1, 0, 9]);
    }
    rx.receive_packet(0, &duplicate).unwrap();
    assert_eq!(rx.next_message().unwrap().payload, &[9]);
    assert!(rx.next_message().is_none());
    assert_eq!(rx.stats().receive_buffer_bytes, 0);
}

#[test]
fn selective_acks_alone_do_not_trigger_premature_loss() {
    let cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
    let mut tx = Transport::new(cfg).unwrap();
    for at in 0..2 {
        tx.send(0, b"one", at).unwrap();
        assert!(tx.next_packet(at, &mut [0; 1500]).unwrap().is_some());
    }
    // Ack 1 in the bitmap under an unknown ack number, then as a
    // duplicate in the main field. Neither supplies a fresh RTT sample.
    tx.receive_packet(100, &[0, 0, 1, 2, 0, 1, 0, 0, 0, 0, 0])
        .unwrap();
    tx.receive_packet(10_000, &[1, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0])
        .unwrap();
    assert_eq!(tx.stats().packets_acked, 1);
    assert_eq!(tx.stats().packets_lost, 0);
    tx.receive_packet(3_000_000, &[2, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0])
        .unwrap();
    assert_eq!(tx.stats().packets_lost, 1);
}

#[test]
fn expiry_can_discard_more_messages_than_the_reuse_pool_can_hold() {
    let cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)
        .with_time_to_live_us(1)
        .with_max_queued(300)]);
    let mut tx = Transport::new(cfg).unwrap();
    for _ in 0..300 {
        tx.send(0, b"expired", 0).unwrap();
    }
    assert_eq!(tx.queued_unreliable(), 300);
    tx.next_packet(10, &mut [0; 1500]).unwrap();
    assert_eq!(tx.queued_unreliable(), 0);
    assert_eq!(tx.stats().unreliable_dropped, 300);
}

#[test]
fn a_full_ack_queue_still_advances_to_the_newest_packet() {
    let cfg = TransportConfig::new(&[ChannelConfig::new(ChannelKind::Unreliable)]);
    let mut rx = Transport::new(cfg).unwrap();
    for seq in 0..1100 {
        let mut p = packet(seq, &[]);
        p.extend_from_slice(&[0, 0, 0, 0, 1, 0, 42]);
        rx.receive_packet(1, &p).unwrap();
        assert_eq!(rx.next_message().unwrap().payload, &[42]);
    }
    assert_eq!(rx.stats().packets_received, 1100);
    let mut b = [0; 1500];
    let mut next = 76u16; // oldest sequence still in the 1024-entry window
    while rx.next_packet(2, &mut b).unwrap().is_some() {
        let ack = u16::from_le_bytes([b[3], b[4]]);
        assert!(ack >= next && ack - next <= 32, "gap from {next} to {ack}");
        let bitmap = u32::from_le_bytes(b[5..9].try_into().unwrap());
        for i in 0..(ack - next) {
            assert_ne!(bitmap & (1 << i), 0);
        }
        next = ack + 1;
    }
    assert_eq!(next, 1100);
}
