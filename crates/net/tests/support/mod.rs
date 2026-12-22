//! A seeded, deterministic simulated network for the integration tests.
//!
//! Two one-way links make a path. Each datagram handed to a link is
//! independently lost, duplicated, and delayed by a base latency plus
//! uniform jitter; jitter alone reorders datagrams, and an extra reorder
//! probability holds some back further. Everything is driven by a
//! caller-advanced clock in microseconds and a seed, so a failing run
//! replays exactly.

#![allow(
    dead_code,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    reason = "a shared fixture: not every test uses every helper, and the arithmetic is on small known values"
)]

/// `SplitMix64`: small, fast, and good enough to drive network faults.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `0..bound` (bound > 0).
    pub fn below(&mut self, bound: u64) -> u64 {
        ((u128::from(self.next_u64()) * u128::from(bound)) >> 64) as u64
    }

    /// True with probability `ppm` parts per million.
    pub fn chance(&mut self, ppm: u32) -> bool {
        self.below(1_000_000) < u64::from(ppm)
    }

    pub fn fill(&mut self, bytes: &mut [u8]) {
        for b in bytes {
            *b = self.next_u64() as u8;
        }
    }
}

/// Fault model for one direction of a path.
#[derive(Clone, Copy, Debug)]
pub struct LinkConfig {
    /// One-way base latency.
    pub latency_us: u64,
    /// Uniform jitter added on top of the latency: `0..=jitter_us`.
    pub jitter_us: u64,
    /// Probability a datagram is dropped, parts per million.
    pub loss_ppm: u32,
    /// Probability a datagram is delivered twice, parts per million.
    pub duplicate_ppm: u32,
    /// Probability a datagram is held back an extra latency, parts per
    /// million (reordering beyond what jitter causes).
    pub reorder_ppm: u32,
}

impl LinkConfig {
    pub const PERFECT: Self = Self {
        latency_us: 0,
        jitter_us: 0,
        loss_ppm: 0,
        duplicate_ppm: 0,
        reorder_ppm: 0,
    };

    /// A link with `latency_ms` one way, `jitter_ms` of jitter and the
    /// given loss percentage, with 1% duplication and 2% extra reordering.
    pub fn lossy(latency_ms: u64, jitter_ms: u64, loss_percent: u32) -> Self {
        Self {
            latency_us: latency_ms * 1000,
            jitter_us: jitter_ms * 1000,
            loss_ppm: loss_percent * 10_000,
            duplicate_ppm: 10_000,
            reorder_ppm: 20_000,
        }
    }
}

/// What a link did.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkStats {
    pub sent: u64,
    pub sent_bytes: u64,
    pub dropped: u64,
    pub duplicated: u64,
    pub delivered: u64,
    pub delivered_bytes: u64,
}

#[derive(Clone, Debug)]
struct InFlight {
    due_us: u64,
    order: u64,
    bytes: Vec<u8>,
}

/// One direction of a simulated path.
#[derive(Clone, Debug)]
pub struct Link {
    pub config: LinkConfig,
    rng: Rng,
    in_flight: Vec<InFlight>,
    order: u64,
    pub stats: LinkStats,
}

impl Link {
    pub fn new(config: LinkConfig, seed: u64) -> Self {
        Self {
            config,
            rng: Rng::new(seed),
            in_flight: Vec::new(),
            order: 0,
            stats: LinkStats::default(),
        }
    }

    fn delay(&mut self) -> u64 {
        let jitter = if self.config.jitter_us == 0 {
            0
        } else {
            self.rng.below(self.config.jitter_us + 1)
        };
        let extra = if self.rng.chance(self.config.reorder_ppm) {
            self.config.latency_us.max(1000)
        } else {
            0
        };
        self.config.latency_us + jitter + extra
    }

    /// Hands a datagram to the link at `now_us`.
    pub fn send(&mut self, now_us: u64, bytes: &[u8]) {
        self.stats.sent += 1;
        self.stats.sent_bytes += bytes.len() as u64;
        if self.rng.chance(self.config.loss_ppm) {
            self.stats.dropped += 1;
            return;
        }
        let copies = if self.rng.chance(self.config.duplicate_ppm) {
            self.stats.duplicated += 1;
            2
        } else {
            1
        };
        for _ in 0..copies {
            let due_us = now_us + self.delay();
            self.order += 1;
            self.in_flight.push(InFlight {
                due_us,
                order: self.order,
                bytes: bytes.to_vec(),
            });
        }
    }

    /// Removes every datagram due at or before `now_us`, in arrival order.
    pub fn arrivals(&mut self, now_us: u64) -> Vec<Vec<u8>> {
        let mut due: Vec<InFlight> = Vec::new();
        let mut i = 0;
        while i < self.in_flight.len() {
            if self.in_flight[i].due_us <= now_us {
                due.push(self.in_flight.swap_remove(i));
            } else {
                i += 1;
            }
        }
        due.sort_by_key(|d| (d.due_us, d.order));
        self.stats.delivered += due.len() as u64;
        self.stats.delivered_bytes += due.iter().map(|d| d.bytes.len() as u64).sum::<u64>();
        due.into_iter().map(|d| d.bytes).collect()
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }
}

/// A two-way path between `a` and `b`.
#[derive(Clone, Debug)]
pub struct Path {
    pub a_to_b: Link,
    pub b_to_a: Link,
}

impl Path {
    pub fn symmetric(config: LinkConfig, seed: u64) -> Self {
        Self {
            a_to_b: Link::new(config, seed),
            b_to_a: Link::new(config, seed ^ 0x5eed_0fba),
        }
    }
}
