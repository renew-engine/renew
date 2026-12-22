//! Client prediction against an authoritative server over a simulated
//! network: the server's input queue, the client's reconciliation, and the
//! tick pacer that keeps the server's input buffer near its target.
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

use renew_fixed::Fixed;
use renew_net::predict::{
    InputQueue, InputQueueConfig, InputSource, Predictor, TickPacer, read_input_batch,
    write_input_batch,
};
use support::{LinkConfig, Path};

const TICK_US: u64 = 16_667;

/// The player: a position on a line, moved by inputs of -1, 0 or +1 a
/// tick, three units per step.
#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "the shape `Predictor` calls a step function with"
)]
fn step(position: &mut i64, input: &i8) {
    *position += 3 * i64::from(*input);
}

fn input_for(sequence: u32) -> i8 {
    match (sequence / 40) % 3 {
        0 => 1,
        1 => -1,
        _ => 0,
    }
}

struct Outcome {
    corrections: u64,
    max_replayed: u32,
    repeated: u64,
    neutral: u64,
    final_depth: f64,
    agreed: bool,
}

fn run(link: LinkConfig, seed: u64, pace: bool, ticks: u32) -> Outcome {
    let mut path = Path::symmetric(link, seed);
    let mut predictor: Predictor<i8, i64> = Predictor::new(0, 128, 0);
    let mut queue = InputQueue::new(InputQueueConfig::new(), 0i8);
    let mut pacer = TickPacer::new(
        Fixed::from_int(2),
        Fixed::from_ratio(1, 20),
        Fixed::from_ratio(1, 64),
    );
    let mut server_position = 0i64;
    let mut server_tick = 0u32;
    let mut next_server_us = TICK_US;
    let mut next_client_us = TICK_US;
    let mut sent_inputs = 0u32;
    let mut buf = [0u8; 1200];
    let mut inputs = Vec::new();
    let mut now = 0u64;
    let end_us = u64::from(ticks) * TICK_US;
    let mut depth_sum = 0.0;
    let mut depth_samples = 0u32;
    let mut active = None;
    // Run past the last input until everything is acknowledged.
    while now < end_us + 3_000_000 {
        now += 1000;
        // Client: read server states, then tick on its own paced clock.
        for packet in path.b_to_a.arrivals(now) {
            let processed = u32::from_le_bytes(packet[0..4].try_into().unwrap());
            let state = i64::from_le_bytes(packet[4..12].try_into().unwrap());
            let depth = Fixed::from_bits(i64::from_le_bytes(packet[12..20].try_into().unwrap()));
            if packet[20] == 1 {
                predictor.reconcile(processed, &state, |a, b| a == b, step);
            }
            pacer.report(depth);
        }
        if now >= next_client_us && now < end_us {
            let interval = if pace {
                pacer.interval_us(TICK_US)
            } else {
                TICK_US
            };
            next_client_us += interval;
            let input = input_for(sent_inputs);
            predictor.predict(input, step).unwrap();
            sent_inputs += 1;
            inputs.clear();
            let mut first = None;
            for (sequence, input) in predictor.unacknowledged().take(64) {
                first.get_or_insert(sequence);
                inputs.push(input.cast_unsigned());
            }
            let len = write_input_batch(&mut buf, first.unwrap(), 1, &inputs).unwrap();
            path.a_to_b.send(now, &buf[..len]);
        }
        // Server: read input batches, then tick at exactly 60 Hz.
        for packet in path.a_to_b.arrivals(now) {
            let batch = read_input_batch(&packet).unwrap();
            for (sequence, input) in batch.iter() {
                queue.push(sequence, input[0].cast_signed());
            }
        }
        if now >= next_server_us {
            next_server_us += TICK_US;
            server_tick += 1;
            let (input, source) = queue.pop();
            if !matches!(source, InputSource::Neutral) || queue.last_processed().is_some() {
                step(&mut server_position, &input);
            }
            // Something the client cannot predict: a knockback every two
            // seconds.
            if server_tick.is_multiple_of(120) && now < end_us {
                server_position += 50;
            }
            let mut message = [0u8; 21];
            message[0..4].copy_from_slice(&queue.last_processed().unwrap_or(0).to_le_bytes());
            message[4..12].copy_from_slice(&server_position.to_le_bytes());
            message[12..20].copy_from_slice(&queue.smoothed_depth().to_bits().to_le_bytes());
            message[20] = u8::from(queue.last_processed().is_some());
            path.b_to_a.send(now, &message);
            // Buffer depth over the second half of active play.
            if now > end_us / 2 && now < end_us {
                depth_sum += queue.smoothed_depth().to_bits() as f64 / 65536.0;
                depth_samples += 1;
            }
            if now >= end_us && active.is_none() {
                active = Some(queue.stats());
            }
        }
    }
    let agreed = *predictor.state() == server_position && predictor.pending() == 0;
    let stats = active.unwrap();
    Outcome {
        corrections: predictor.stats().corrected,
        max_replayed: predictor.stats().max_replayed,
        repeated: stats.repeated,
        neutral: stats.neutral,
        final_depth: depth_sum / f64::from(depth_samples),
        agreed,
    }
}

#[test]
fn prediction_reconciles_with_the_authoritative_server() {
    for (label, link, pace) in [
        (
            "50 ms, no loss, paced",
            LinkConfig {
                latency_us: 50_000,
                ..LinkConfig::PERFECT
            },
            true,
        ),
        (
            "50 ms +0-15 ms, 10% loss, unpaced",
            LinkConfig::lossy(50, 15, 10),
            false,
        ),
        (
            "50 ms +0-15 ms, 10% loss, paced",
            LinkConfig::lossy(50, 15, 10),
            true,
        ),
    ] {
        let o = run(link, 0x9e3, pace, 1200);
        println!(
            "{label}: {} corrections over 20 s (10 knockbacks), deepest replay {} inputs, \
             server repeated {} and went neutral {} times, mean buffer depth {:.2}",
            o.corrections, o.max_replayed, o.repeated, o.neutral, o.final_depth
        );
        assert!(o.agreed, "{label}: client and server disagree at the end");
        assert!(
            o.corrections >= 9,
            "{label}: every knockback forces a correction"
        );
        assert!(
            (3..=20).contains(&o.max_replayed),
            "{label}: a replay spans about a round trip of inputs, got {}",
            o.max_replayed
        );
        if pace {
            assert!(
                (0.5..4.0).contains(&o.final_depth),
                "{label}: the pacer holds the buffer near its target, got {}",
                o.final_depth
            );
        }
    }
}

/// m2: a negative adjustment limit is read as its magnitude instead of
/// panicking in a clamp.
#[test]
fn a_negative_adjustment_limit_does_not_panic() {
    let limit = Fixed::from_ratio(1, 16);
    let mut negative = TickPacer::new(
        Fixed::from_int(2),
        Fixed::ZERO - limit,
        Fixed::from_ratio(1, 64),
    );
    let mut positive = TickPacer::new(Fixed::from_int(2), limit, Fixed::from_ratio(1, 64));
    for depth in [0, 2, 40] {
        negative.report(Fixed::from_int(depth));
        positive.report(Fixed::from_int(depth));
        assert_eq!(negative.interval_scale(), positive.interval_scale());
    }
}
