//! The transport's steady state allocates nothing: once warmed up, a full
//! exchange (send on reliable and unreliable channels, build packets,
//! receive them, deliver, acknowledge, and refuse a hostile packet)
//! performs no heap allocation.
//!
//! One test in this file: the counting allocator is process-wide, and two
//! counting tests in one binary would race.

use renew_memory::CountingAllocator;
use renew_memory::counters::quiet_window;
use renew_net::transport::{ChannelConfig, ChannelKind, Transport, TransportConfig};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const TICK_US: u64 = 16_667;

struct Rig {
    a: Transport,
    b: Transport,
    now: u64,
    packet: [u8; 1500],
    delivered: u64,
}

impl Rig {
    #[allow(
        clippy::expect_used,
        reason = "a fixture that cannot be built is a failure of the fixture"
    )]
    fn pump(&mut self, junk: &[u8]) {
        self.now = self.now.saturating_add(TICK_US);
        let reliable = [7u8; 96];
        let unreliable = [9u8; 40];
        // The window is never full in this exchange: every message is
        // acknowledged within a tick or two.
        let _ = self.a.send(0, &reliable, self.now);
        let _ = self.a.send(1, &unreliable, self.now);
        while let Some(len) = self
            .a
            .next_packet(self.now, &mut self.packet)
            .expect("room")
        {
            let packet = self.packet.get(..len).unwrap_or_default();
            let _ = self.b.receive_packet(self.now, packet);
        }
        let _ = self.b.receive_packet(self.now, junk);
        while self.b.next_message().is_some() {
            self.delivered = self.delivered.saturating_add(1);
        }
        while let Some(len) = self
            .b
            .next_packet(self.now, &mut self.packet)
            .expect("room")
        {
            let packet = self.packet.get(..len).unwrap_or_default();
            let _ = self.a.receive_packet(self.now, packet);
        }
    }
}

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
#[allow(
    clippy::expect_used,
    reason = "a fixture that cannot be built is a failure of the fixture, and its message is the report"
)]
fn a_warmed_up_exchange_allocates_nothing() {
    let config = TransportConfig::new(&[
        ChannelConfig::new(ChannelKind::ReliableOrdered),
        ChannelConfig::new(ChannelKind::UnreliableSequenced),
    ]);
    let mut rig = Rig {
        a: Transport::new(config.clone()).expect("valid"),
        b: Transport::new(config).expect("valid"),
        now: 0,
        packet: [0u8; 1500],
        delivered: 0,
    };
    // A header with an undefined flag bit: refused every pump.
    let junk = [0u8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 1, 0, 1];
    let mut probe = Transport::new(rig.b.config().clone()).expect("valid");
    assert!(
        probe.receive_packet(0, &junk).is_err(),
        "the junk must be refused"
    );
    // Every sent-packet slot is used once before the window, so the
    // bookkeeping vectors have all reached their working size.
    for _ in 0..1500 {
        rig.pump(&junk);
    }
    let before = rig.delivered;
    quiet_window(5, || {
        for _ in 0..64 {
            rig.pump(&junk);
        }
    })
    .expect("the transport's steady state allocated");
    assert!(
        rig.delivered > before,
        "the window delivered nothing, so it proved nothing"
    );
}
