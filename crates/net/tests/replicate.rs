//! State replication end to end: quantisation accuracy, delta snapshots
//! over a lossy simulated network, budgets and priority, interest,
//! interpolation, and hostile input.
//!
//! Run with `--nocapture` to see the bandwidth figures.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::print_stdout,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::float_arithmetic,
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "test fixtures: a failed fixture is the report, the arithmetic is on small known               values, and the figures printed are measurements in degrees and bytes"
)]

mod support;

use renew_fixed::{Angle, Fixed, Quat, Vec3};
use renew_net::replicate::{
    AckOutcome, EntityRef, EntityType, Everything, FieldSpec, Interest, InterpolationBuffer,
    InterpolationConfig, Limits, PlaybackClock, QuatQuantizer, RangeQuantizer, ReceiveError,
    SampleKind, SampleTrack, Schema, SenderConfig, SignedQuantizer, SnapshotReceiver,
    SnapshotSender, UnitVec3Quantizer, Vec3Quantizer, World,
};
use support::{LinkConfig, Path, Rng};

const TICK_US: u64 = 16_667;

/// A closure as an interest hook, with the entity lifetime made generic.
fn interest<F: Fn(u32, EntityRef<'_>) -> Option<u32>>(f: F) -> F {
    f
}

fn fixed_in(rng: &mut Rng, low: i32, high: i32) -> Fixed {
    let span = (i64::from(high) - i64::from(low)) << 16;
    Fixed::from_bits((i64::from(low) << 16) + rng.below(span as u64 + 1) as i64)
}

fn random_rotation(rng: &mut Rng) -> Quat {
    let axis = Vec3::new(
        fixed_in(rng, -1, 1),
        fixed_in(rng, -1, 1),
        fixed_in(rng, -1, 1),
    )
    .unit_or(Vec3::Y);
    Quat::from_axis_angle(axis, Angle::from_bits(rng.next_u64() as u32))
}

/// Degrees in an angle, for readable bounds.
fn degrees(angle: Angle) -> f64 {
    let bits = angle.to_bits();
    let bits = bits.min(bits.wrapping_neg());
    f64::from(bits) * 360.0 / 4_294_967_296.0
}

// ---------------------------------------------------------------- quantisation

#[test]
fn range_quantizer_round_trips_within_its_stated_error() {
    let mut rng = Rng::new(11);
    for bits in [1u32, 4, 8, 12, 16, 20, 24] {
        let q = RangeQuantizer::new(Fixed::from_int(-512), Fixed::from_int(512), bits).unwrap();
        let bound = q.max_error();
        let mut worst = 0i64;
        for _ in 0..4000 {
            let v = fixed_in(&mut rng, -512, 512);
            let back = q.dequantize(q.quantize(v));
            worst = worst.max((back.to_bits() - v.to_bits()).abs());
        }
        assert!(
            worst <= bound.to_bits(),
            "{bits} bits: error {worst} raw above the stated {}",
            bound.to_bits()
        );
        // Every code is its own value: the inverse is exact on codes.
        let codes: Vec<u64> = if bits <= 12 {
            (0..=q.max_code()).collect()
        } else {
            (0..2000).map(|_| rng.below(q.max_code() + 1)).collect()
        };
        for code in codes {
            assert_eq!(
                q.quantize(q.dequantize(code)),
                code,
                "{bits} bits, code {code}"
            );
        }
        assert_eq!(q.dequantize(0), q.min());
        assert_eq!(q.dequantize(q.max_code()), q.max());
        assert_eq!(q.quantize(Fixed::from_int(-10_000)), 0, "clamps below");
        assert_eq!(
            q.quantize(Fixed::from_int(10_000)),
            q.max_code(),
            "clamps above"
        );
    }
    // More codes than raw values would give two codes one value.
    assert!(RangeQuantizer::new(Fixed::ZERO, Fixed::ONE, 17).is_err());
    assert!(RangeQuantizer::new(Fixed::ONE, Fixed::ZERO, 8).is_err());
    assert!(RangeQuantizer::new(Fixed::ZERO, Fixed::ONE, 0).is_err());
}

#[test]
fn signed_quantizer_is_symmetric_and_exact_at_rest() {
    let mut rng = Rng::new(12);
    let q = SignedQuantizer::new(Fixed::from_int(8), 12).unwrap();
    assert_eq!(q.quantize(Fixed::ZERO), 0);
    assert_eq!(q.dequantize(0), Fixed::ZERO);
    assert_eq!(q.quantize(Fixed::from_int(100)), q.max_code() as i64);
    for _ in 0..4000 {
        let v = fixed_in(&mut rng, -8, 8);
        let code = q.quantize(v);
        assert_eq!(q.quantize(-v), -code, "negation commutes");
        let back = q.decode(q.encode(v));
        assert!((back.to_bits() - v.to_bits()).abs() <= q.max_error().to_bits());
        assert!(q.encode(v) < 1 << 12, "fits its field");
    }
}

#[test]
fn unit_vectors_survive_octahedral_packing() {
    let mut rng = Rng::new(13);
    for (bits, limit) in [(8u32, 1.0), (12, 0.07), (16, 0.01)] {
        let q = UnitVec3Quantizer::new(bits).unwrap();
        let mut worst = 0.0f64;
        for _ in 0..3000 {
            let v = Vec3::new(
                fixed_in(&mut rng, -1, 1),
                fixed_in(&mut rng, -1, 1),
                fixed_in(&mut rng, -1, 1),
            )
            .unit_or(Vec3::X);
            let back = q.dequantize(q.quantize(v));
            assert!(
                back.length().to_bits().abs_diff(Fixed::ONE.to_bits()) <= 4,
                "unit length"
            );
            worst = worst.max(degrees(v.angle_between(back)));
        }
        println!("octahedral unit vector at {bits} bits per axis: worst {worst:.4} degrees");
        assert!(worst < limit, "{bits} bits: {worst} degrees");
    }
    let q = UnitVec3Quantizer::new(10).unwrap();
    assert_eq!(q.dequantize(q.quantize(Vec3::ZERO)), Vec3::Z);
    for axis in [Vec3::X, Vec3::Y, Vec3::Z, -Vec3::X, -Vec3::Y, -Vec3::Z] {
        let back = q.dequantize(q.quantize(axis));
        assert!(
            degrees(axis.angle_between(back)) < 0.2,
            "{axis:?} -> {back:?}"
        );
    }
}

#[test]
fn smallest_three_quaternions_are_accurate() {
    let mut rng = Rng::new(14);
    for (bits, limit) in [(7u32, 2.0), (10, 0.2), (16, 0.01)] {
        let q = QuatQuantizer::new(bits).unwrap();
        let mut worst = 0.0f64;
        for _ in 0..3000 {
            let rotation = random_rotation(&mut rng);
            let packed = q.pack(rotation);
            assert!(packed < 1u64 << q.packed_bits());
            let back = q.unpack(packed);
            assert_eq!(
                back,
                q.unpack(q.pack(-rotation)),
                "q and -q are one rotation"
            );
            let (index, parts) = q.to_parts(rotation);
            assert_eq!(q.from_parts(index, parts), back);
            assert!(back.is_normalized(Fixed::from_bits(8)));
            worst = worst.max(degrees(rotation.angle_to(back)));
        }
        println!("smallest-three at {bits} bits per component: worst {worst:.4} degrees");
        assert!(worst < limit, "{bits} bits: {worst} degrees");
    }
    let q = QuatQuantizer::new(9).unwrap();
    assert_eq!(q.packed_bits(), 29);
    assert_eq!(q.unpack(q.pack(Quat::IDENTITY)), Quat::IDENTITY);
}

// ---------------------------------------------------------------- a world

/// Whether two worlds hold the same entities with the same values,
/// whatever their stamps.
fn same_state(a: &World, b: &World) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.id == y.id && x.ty == y.ty && x.values == y.values)
}

/// Every entity's values are exactly the server's at the tick it is
/// stamped with.
fn assert_stamps_hold(view: &World, server: &[World]) {
    for e in view.iter() {
        let then = server[e.since as usize]
            .get(e.id)
            .unwrap_or_else(|| panic!("entity {} did not exist at tick {}", e.id, e.since));
        assert_eq!(
            then.values, e.values,
            "entity {} as of tick {}",
            e.id, e.since
        );
        assert!(e.since <= view.tick());
    }
}

/// The quantisers and schema of the test world.
struct Fixture {
    schema: Schema,
    mover: EntityType,
    pickup: EntityType,
    position: Vec3Quantizer,
    coarse: Vec3Quantizer,
    rotation: QuatQuantizer,
    velocity: SignedQuantizer,
}

impl Fixture {
    fn new() -> Self {
        let position = Vec3Quantizer::uniform(
            RangeQuantizer::new(Fixed::from_int(-512), Fixed::from_int(512), 20).unwrap(),
        );
        let coarse = Vec3Quantizer::uniform(
            RangeQuantizer::new(Fixed::from_int(-512), Fixed::from_int(512), 16).unwrap(),
        );
        let rotation = QuatQuantizer::new(10).unwrap();
        let velocity = SignedQuantizer::new(Fixed::from_int(8), 12).unwrap();
        let pos = FieldSpec::new(20).unwrap().with_delta(9).unwrap();
        let index = FieldSpec::new(2).unwrap();
        let rot = FieldSpec::new(10).unwrap().with_delta(5).unwrap();
        let vel = FieldSpec::new(12).unwrap().with_delta(6).unwrap();
        let state = FieldSpec::new(4).unwrap().with_max(9).unwrap();
        let mut schema = Schema::new();
        let mover = schema
            .add_type(&[pos, pos, pos, index, rot, rot, rot, vel, vel, vel, state])
            .unwrap();
        let spot = FieldSpec::new(16).unwrap();
        let kind = FieldSpec::new(3).unwrap().with_max(5).unwrap();
        let pickup = schema.add_type(&[spot, spot, spot, kind]).unwrap();
        Self {
            schema,
            mover,
            pickup,
            position,
            coarse,
            rotation,
            velocity,
        }
    }
}

#[derive(Clone)]
struct Body {
    id: u32,
    mover: bool,
    position: Vec3,
    heading: Vec3,
    yaw: u32,
    moving: bool,
    state: u64,
}

/// A small deterministic world: movers wander, start and stop; pickups
/// sit still.
struct Sim {
    bodies: Vec<Body>,
    rng: Rng,
}

impl Sim {
    fn new(count: u32, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let bodies = (0..count)
            .map(|i| {
                let mover = i % 4 != 3;
                Body {
                    id: 1 + i * 3,
                    mover,
                    position: Vec3::new(
                        fixed_in(&mut rng, -100, 100),
                        Fixed::ZERO,
                        fixed_in(&mut rng, -100, 100),
                    ),
                    heading: Vec3::new(
                        fixed_in(&mut rng, -1, 1),
                        Fixed::ZERO,
                        fixed_in(&mut rng, -1, 1),
                    ),
                    yaw: rng.next_u64() as u32,
                    moving: mover && rng.chance(250_000),
                    state: rng.below(10),
                }
            })
            .collect();
        Self { bodies, rng }
    }

    fn step(&mut self, all_move: bool) {
        let dt = Fixed::from_ratio(1, 60);
        for body in self.bodies.iter_mut().filter(|b| b.mover) {
            if all_move {
                body.moving = true;
            } else if self.rng.chance(if body.moving { 30_000 } else { 10_000 }) {
                body.moving = !body.moving;
                body.state = self.rng.below(10);
            }
            if body.moving {
                body.position += body.heading * Fixed::from_ratio(3, 2) * dt;
                body.yaw = body.yaw.wrapping_add(4_000_000);
            }
        }
    }

    fn fill(&self, fx: &Fixture, world: &mut World, tick: u64) {
        world.begin(tick);
        for body in &self.bodies {
            if body.mover {
                let [px, py, pz] = fx.position.quantize(body.position);
                let rotation = Quat::from_axis_angle(Vec3::Y, Angle::from_bits(body.yaw));
                let (index, [a, b, c]) = fx.rotation.to_parts(rotation);
                let velocity = if body.moving {
                    body.heading * Fixed::from_ratio(3, 2)
                } else {
                    Vec3::ZERO
                };
                let values = [
                    px,
                    py,
                    pz,
                    index,
                    a,
                    b,
                    c,
                    fx.velocity.encode(velocity.x),
                    fx.velocity.encode(velocity.y),
                    fx.velocity.encode(velocity.z),
                    body.state,
                ];
                world.push(body.id, fx.mover, &values).unwrap();
            } else {
                let [px, py, pz] = fx.coarse.quantize(body.position);
                world
                    .push(body.id, fx.pickup, &[px, py, pz, body.state % 6])
                    .unwrap();
            }
        }
    }
}

// ---------------------------------------------------------------- bandwidth

#[derive(Debug, Default, PartialEq, Eq)]
struct Run {
    full_bytes: u64,
    full_count: u64,
    delta_bytes: u64,
    delta_count: u64,
    always_full_bytes: u64,
    decoded: u64,
    stale: u64,
    missing: u64,
    sender_digest: u64,
    receiver_digest: u64,
}

fn bandwidth_run(loss_percent: u32, seed: u64, ticks: u64) -> Run {
    let fx = Fixture::new();
    let mut sim = Sim::new(64, seed);
    let mut path = Path::symmetric(LinkConfig::lossy(50, 10, loss_percent), seed ^ 0xabc);
    let mut sender = SnapshotSender::new(7, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut never_acked = SnapshotSender::new(8, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut sent: Vec<World> = Vec::new();
    let mut server: Vec<World> = Vec::new();
    let mut out = [0u8; 1200];
    let mut run = Run::default();
    for tick in 0..ticks {
        let now = tick * TICK_US;
        sim.step(false);
        sim.fill(&fx, &mut world, tick);
        server.push(world.clone());

        let full = never_acked
            .encode(&world, &Everything, 1200, &mut out)
            .unwrap();
        assert_eq!(full.baseline, None);
        run.always_full_bytes += full.bytes as u64;

        let report = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
        assert_eq!(report.deferred, 0, "an ample budget defers nothing");
        let view = sender.sent_view(report.sequence).unwrap();
        assert!(
            same_state(view, &world),
            "with room for everything, the view is the world"
        );
        assert_eq!(sent.len(), report.sequence as usize);
        sent.push(view.clone());
        if report.baseline.is_some() {
            run.delta_bytes += report.bytes as u64;
            run.delta_count += 1;
        } else {
            run.full_bytes += report.bytes as u64;
            run.full_count += 1;
        }
        path.a_to_b.send(now, &out[..report.bytes]);

        for packet in path.a_to_b.arrivals(now) {
            match receiver.receive(&packet) {
                Ok(received) => {
                    run.decoded += 1;
                    let view = receiver.world().unwrap();
                    assert_eq!(
                        view, &sent[received.sequence as usize],
                        "the client holds exactly the server's sent view"
                    );
                    assert!(same_state(view, &server[received.tick as usize]));
                    assert_stamps_hold(view, &server);
                    path.b_to_a.send(now, &received.ack().to_le_bytes());
                }
                Err(ReceiveError::Stale { .. }) => run.stale += 1,
                Err(ReceiveError::MissingBaseline { .. }) => run.missing += 1,
                Err(err) => panic!("a snapshot this sender wrote was refused: {err}"),
            }
        }
        for ack in path.b_to_a.arrivals(now) {
            let sequence = u32::from_le_bytes(ack.try_into().unwrap());
            let outcome = sender.ack(sequence);
            assert_ne!(outcome, AckOutcome::Unknown);
        }
    }
    run.sender_digest = sender.digest();
    run.receiver_digest = receiver.digest();
    run
}

#[test]
fn deltas_are_small_and_the_client_matches_the_server_under_loss() {
    for loss in [0u32, 5, 20] {
        let run = bandwidth_run(loss, 21, 900);
        let full = run.always_full_bytes as f64 / 900.0;
        let delta = run.delta_bytes as f64 / run.delta_count.max(1) as f64;
        println!(
            "64 entities, 50 ms +10 ms jitter, {loss:>2}% loss: full {full:.1} B/snapshot, \
             delta {delta:.1} B/snapshot ({} deltas, {} fulls sent; {} decoded, {} stale, \
             {} missing baseline)",
            run.delta_count, run.full_count, run.decoded, run.stale, run.missing
        );
        assert!(run.decoded > 900 * u64::from(100 - loss) / 100 * 9 / 10);
        assert!(run.delta_count > run.full_count * 20, "deltas dominate");
        assert!(
            delta * 4.0 < full,
            "deltas are a quarter of a full snapshot or less"
        );
        assert_eq!(
            run.missing, 0,
            "the receiver ring outlives the baseline age"
        );
    }
}

#[test]
fn replication_is_deterministic() {
    let a = bandwidth_run(10, 33, 300);
    let b = bandwidth_run(10, 33, 300);
    assert_eq!(a, b);
    let c = bandwidth_run(10, 34, 300);
    assert_ne!(a.sender_digest, c.sender_digest);
}

#[test]
fn a_static_world_costs_only_a_header() {
    let fx = Fixture::new();
    let sim = Sim::new(64, 5);
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    for tick in 0..4 {
        sim.fill(&fx, &mut world, tick);
        let report = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
        let received = receiver.receive(&out[..report.bytes]).unwrap();
        assert_eq!(sender.ack(received.ack()), AckOutcome::Advanced);
        if tick > 0 {
            assert_eq!(report.written, 0);
            // Sequence, epoch, flags, baseline age, tick delta, count.
            assert!(report.bytes <= 7, "{} bytes for nothing", report.bytes);
        }
    }
    assert_eq!(sender.ack(0), AckOutcome::Stale);
    assert_eq!(sender.ack(99), AckOutcome::Unknown);
}

// ---------------------------------------------------------------- budget and priority

#[test]
fn a_tight_budget_starves_nobody_and_is_never_exceeded() {
    const BUDGET: usize = 160;
    let fx = Fixture::new();
    let mut sim = Sim::new(64, 8);
    let mut path = Path::symmetric(LinkConfig::lossy(30, 5, 5), 99);
    let mut sender = SnapshotSender::new(1, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    let urgent = 1 + 3 * 5;
    let hook = interest(|_client, e: EntityRef<'_>| Some(if e.id == urgent { 16 } else { 1 }));
    // Per entity, what the client presents: the newest stamp it has seen,
    // how many times that moved forward, and the longest wait between.
    let mut newest = vec![None::<u64>; 256];
    let mut fresh = vec![0u64; 256];
    let mut longest_wait = 0u64;
    let mut server: Vec<World> = Vec::new();
    let mut deferred_seen = false;
    for tick in 0..600u64 {
        let now = tick * TICK_US;
        sim.step(true);
        sim.fill(&fx, &mut world, tick);
        server.push(world.clone());
        let report = sender.encode(&world, &hook, BUDGET, &mut out).unwrap();
        assert!(
            report.bytes <= BUDGET,
            "{} bytes over a {BUDGET} budget",
            report.bytes
        );
        deferred_seen |= report.deferred > 0;
        path.a_to_b.send(now, &out[..report.bytes]);
        for packet in path.a_to_b.arrivals(now) {
            let Ok(received) = receiver.receive(&packet) else {
                continue;
            };
            path.b_to_a.send(now, &received.ack().to_le_bytes());
            let view = receiver.world().unwrap();
            assert_eq!(Some(view), sender.sent_view(received.sequence));
            assert_stamps_hold(view, &server);
            for e in view.iter() {
                let id = e.id as usize;
                if newest[id].is_none_or(|seen| e.since > seen) {
                    if let Some(seen) = newest[id]
                        && tick > 120
                    {
                        longest_wait = longest_wait.max(e.since - seen);
                    }
                    newest[id] = Some(e.since);
                    fresh[id] += 1;
                }
            }
        }
        for ack in path.b_to_a.arrivals(now) {
            sender.ack(u32::from_le_bytes(ack.try_into().unwrap()));
        }
    }
    assert!(deferred_seen, "the budget must actually bind");
    let client = receiver.world().unwrap();
    assert_eq!(client.len(), 64, "every entity was eventually created");
    let movers: Vec<u32> = world
        .iter()
        .filter(|e| e.ty == fx.mover)
        .map(|e| e.id)
        .collect();
    for &id in &movers {
        let seen = newest[id as usize].unwrap();
        assert!(
            599 - seen < 40,
            "entity {id} starved: newest state from tick {seen}"
        );
    }
    let ordinary: Vec<u64> = movers
        .iter()
        .filter(|&&id| id != urgent)
        .map(|&id| fresh[id as usize])
        .collect();
    let mean = ordinary.iter().sum::<u64>() / ordinary.len() as u64;
    println!(
        "{BUDGET}-byte budget, 48 movers all moving: the priority-16 entity got {} fresh states, \
         others {mean} on average; longest wait {longest_wait} ticks",
        fresh[urgent as usize]
    );
    assert!(
        fresh[urgent as usize] > mean * 3 / 2,
        "priority buys frequency"
    );
    assert!(longest_wait < 40);
}

// ---------------------------------------------------------------- interest

#[test]
fn leaving_relevance_removes_and_returning_recreates() {
    let fx = Fixture::new();
    let mut sim = Sim::new(16, 4);
    let mut sender = SnapshotSender::new(3, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    let hidden = 1 + 3 * 5;
    for tick in 0..60u64 {
        sim.step(true);
        sim.fill(&fx, &mut world, tick);
        let away = (20..40).contains(&tick);
        let hook = interest(|client, e: EntityRef<'_>| {
            assert_eq!(client, 3);
            (!(away && e.id == hidden)).then_some(1)
        });
        let report = sender.encode(&world, &hook, 1200, &mut out).unwrap();
        let received = receiver.receive(&out[..report.bytes]).unwrap();
        sender.ack(received.ack());
        let view = receiver.world().unwrap();
        match tick {
            20 => assert_eq!(received.removed, 1),
            40 => assert_eq!(received.created, 1),
            _ => assert_eq!(received.removed, 0),
        }
        if away {
            assert!(view.get(hidden).is_none(), "tick {tick}");
            assert_eq!(view.len(), 15);
        } else {
            assert!(same_state(view, &world), "tick {tick}");
        }
    }
    // A type change under the same id is a re-creation.
    let mut changed = World::new(&fx.schema);
    changed.begin(60);
    for e in world.iter() {
        if e.id == hidden {
            changed.push(e.id, fx.pickup, &[1, 2, 3, 4]).unwrap();
        } else {
            changed.push(e.id, e.ty, e.values).unwrap();
        }
    }
    let report = sender
        .encode(&changed, &Everything, 1200, &mut out)
        .unwrap();
    let received = receiver.receive(&out[..report.bytes]).unwrap();
    assert_eq!((received.created, received.updated), (1, 0));
    assert!(same_state(receiver.world().unwrap(), &changed));
}

// ---------------------------------------------------------------- interpolation

/// Feeds a buffer one sample per tick with the given one-way jitter and
/// renders at 240 Hz; returns the samples drawn after a warm-up.
fn play(
    jitter_us: u64,
    seconds: u64,
    seed: u64,
) -> (InterpolationBuffer<Fixed>, Vec<(Fixed, SampleKind)>) {
    let mut rng = Rng::new(seed);
    let mut buffer = InterpolationBuffer::new(InterpolationConfig::new(TICK_US)).unwrap();
    let ticks = seconds * 60;
    let mut pending: Vec<(u64, u64)> = (0..ticks)
        .map(|tick| {
            let jitter = if jitter_us == 0 {
                0
            } else {
                rng.below(jitter_us + 1)
            };
            (tick * TICK_US + 50_000 + jitter, tick)
        })
        .collect();
    pending.sort_unstable();
    let mut next = 0;
    let mut drawn = Vec::new();
    let frame = 4_167;
    let mut now = 0;
    while now < ticks * TICK_US {
        while next < pending.len() && pending[next].0 <= now {
            let (arrival, tick) = pending[next];
            buffer.push(tick, Fixed::from_int(tick as i32), arrival);
            next += 1;
        }
        buffer.advance(now);
        if now > 2_000_000
            && let Some(sample) = buffer.sample()
        {
            drawn.push((sample.value, sample.kind));
        }
        now += frame;
    }
    (buffer, drawn)
}

#[test]
fn playback_is_smooth_and_monotonic_under_jitter() {
    let (buffer, drawn) = play(15_000, 20, 41);
    let mut smooth = 0;
    for pair in drawn.windows(2) {
        let (a, b) = (pair[0].0, pair[1].0);
        assert!(b >= a, "playback ran backwards: {a} then {b}");
        // One 240 Hz frame is a quarter tick; 5% dilation allows a little more.
        assert!(b - a <= Fixed::from_ratio(27, 100), "a jump of {}", b - a);
        smooth += usize::from(pair[1].1 == SampleKind::Interpolated);
    }
    let share = smooth as f64 / drawn.len() as f64;
    println!(
        "15 ms jitter: {:.2}% interpolated, measured jitter {} us, target delay {} us, \
         smoothed delay {} us",
        share * 100.0,
        buffer.jitter_us(),
        buffer.target_delay_us(),
        buffer.delay_us()
    );
    assert!(share > 0.98, "only {share} of frames interpolated");
}

#[test]
fn extrapolation_is_bounded_and_then_holds() {
    let config = InterpolationConfig::new(TICK_US);
    let mut buffer = InterpolationBuffer::new(config).unwrap();
    for tick in 0..60u64 {
        buffer.push(
            tick,
            Vec3::new(Fixed::from_int(tick as i32), Fixed::ZERO, Fixed::ZERO),
            tick * TICK_US,
        );
        buffer.advance(tick * TICK_US);
    }
    let newest = Fixed::from_int(59);
    let mut seen_extrapolated = false;
    let mut now = 59 * TICK_US;
    let mut last = Fixed::ZERO;
    while now < 59 * TICK_US + 2_000_000 {
        now += 4_000;
        buffer.advance(now);
        let sample = buffer.sample().unwrap();
        let x = sample.value.x;
        assert!(x >= last, "never backwards");
        last = x;
        if sample.kind == SampleKind::Extrapolated {
            seen_extrapolated = true;
            assert!(x > newest);
        }
    }
    let end = buffer.sample().unwrap();
    assert!(seen_extrapolated);
    assert_eq!(end.kind, SampleKind::Held);
    let limit = Fixed::from_int(6) + Fixed::from_ratio(1, 100);
    assert!(
        end.value.x <= newest + limit,
        "extrapolated to {}",
        end.value.x
    );
    assert!(
        end.value.x >= newest + Fixed::from_int(5),
        "held at {}",
        end.value.x
    );

    // Rotations extrapolate along the same turn.
    let mut spin = InterpolationBuffer::new(config).unwrap();
    let turn = |degrees: i32| Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(degrees));
    spin.push(0, turn(0), 0);
    spin.push(1, turn(10), TICK_US);
    let ahead = spin.sample_at(TICK_US + TICK_US / 2).unwrap();
    assert_eq!(ahead.kind, SampleKind::Extrapolated);
    assert!(degrees(ahead.value.angle_to(turn(15))) < 0.05);
    let between = spin.sample_at(TICK_US / 2).unwrap();
    assert!(degrees(between.value.angle_to(turn(5))) < 0.05);
    // The short way round: -q is the same rotation.
    let mut short = InterpolationBuffer::new(config).unwrap();
    short.push(0, turn(0), 0);
    short.push(1, -turn(20), TICK_US);
    let mid = short.sample_at(TICK_US / 2).unwrap();
    assert!(degrees(mid.value.angle_to(turn(10))) < 0.05);
}

#[test]
fn the_delay_grows_with_jitter() {
    let (calm, _) = play(2_000, 20, 51);
    let (rough, drawn) = play(60_000, 20, 52);
    println!(
        "delay: calm target {} us (jitter {} us), rough target {} us (jitter {} us), \
         rough smoothed {} us",
        calm.target_delay_us(),
        calm.jitter_us(),
        rough.target_delay_us(),
        rough.jitter_us(),
        rough.delay_us()
    );
    assert!(rough.jitter_us() > calm.jitter_us() * 5);
    assert!(rough.target_delay_us() > calm.target_delay_us() + 40_000);
    let target = rough.target_delay_us() as i64;
    assert!(
        (rough.delay_us() - target).abs() < target / 4,
        "the clock converged on its target"
    );
    let interpolated = drawn
        .iter()
        .filter(|(_, kind)| *kind == SampleKind::Interpolated)
        .count();
    assert!(interpolated as f64 / drawn.len() as f64 > 0.95);
    // Deterministic, like everything else here.
    let (again, _) = play(60_000, 20, 52);
    assert_eq!(again.digest(), rough.digest());
}

// ---------------------------------------------------------------- hostile input

/// Snapshots exercising every record kind, and the receiver state each
/// expects.
fn hostile_corpus() -> (Fixture, SnapshotReceiver, Vec<u8>, Vec<u8>) {
    let fx = Fixture::new();
    let mut sim = Sim::new(24, 61);
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    sim.fill(&fx, &mut world, 0);
    let first = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
    let full = out[..first.bytes].to_vec();
    receiver.receive(&full).unwrap();
    sender.ack(0);
    sim.step(true);
    let mut next = World::new(&fx.schema);
    next.begin(3);
    for (i, e) in {
        sim.fill(&fx, &mut world, 3);
        world.iter().collect::<Vec<_>>()
    }
    .into_iter()
    .enumerate()
    {
        match i % 6 {
            0 => {}                                                                      // removed
            1 if e.ty == fx.mover => next.push(e.id, fx.pickup, &[5, 6, 7, 2]).unwrap(), // re-created
            _ => next.push(e.id, e.ty, e.values).unwrap(), // updated or unchanged
        }
    }
    next.push(1_000_000, fx.mover, &[1, 2, 3, 0, 4, 5, 6, 0, 0, 0, 9])
        .unwrap(); // created
    let second = sender.encode(&next, &Everything, 1200, &mut out).unwrap();
    assert_eq!(second.baseline, Some(0));
    let delta = out[..second.bytes].to_vec();
    (fx, receiver, full, delta)
}

fn assert_valid(fx: &Fixture, world: &World) {
    let mut copy = World::new(&fx.schema);
    copy.begin(world.tick());
    for e in world.iter() {
        copy.push(e.id, e.ty, e.values)
            .expect("a decoded world obeys its schema");
    }
}

#[test]
fn hostile_snapshots_never_panic_and_never_corrupt() {
    let (fx, receiver, full, delta) = hostile_corpus();
    {
        let mut ok = receiver.clone();
        let applied = ok.receive(&delta).unwrap();
        assert!(applied.created >= 1 && applied.removed >= 1 && applied.updated >= 1);
    }
    // A stale or unanchored snapshot is refused precisely.
    let mut fresh = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    assert_eq!(
        fresh.receive(&delta),
        Err(ReceiveError::MissingBaseline {
            sequence: 1,
            baseline: 0
        })
    );
    let mut stale = receiver.clone();
    assert_eq!(
        stale.receive(&full),
        Err(ReceiveError::Stale {
            sequence: 0,
            newest: 0
        })
    );

    for (name, packet, base) in [("full", &full, &fresh), ("delta", &delta, &receiver)] {
        // Every strict prefix is refused, and leaves the receiver as it was.
        let mut target = base.clone();
        let before = target.digest();
        for len in 0..packet.len() {
            assert!(
                target.receive(&packet[..len]).is_err(),
                "{name} prefix {len}"
            );
            assert_eq!(target.digest(), before);
        }
        let mut longer = packet.clone();
        longer.push(0);
        assert!(
            target.receive(&longer).is_err(),
            "{name} with a trailing byte"
        );
        assert_eq!(target.digest(), before);

        // Bit flips either fail or decode to a valid world.
        let mut rng = Rng::new(71);
        let (mut refused, mut accepted) = (0, 0);
        for _ in 0..3000 {
            let mut mutated = packet.clone();
            for _ in 0..=rng.below(3) {
                let bit = rng.below(mutated.len() as u64 * 8) as usize;
                mutated[bit / 8] ^= 1 << (bit % 8);
            }
            let mut copy = base.clone();
            if copy.receive(&mutated).is_ok() {
                accepted += 1;
                assert_valid(&fx, copy.world().unwrap());
            } else {
                refused += 1;
                assert_eq!(copy.digest(), base.digest());
            }
        }
        println!(
            "{name} snapshot, 3000 bit flips: {refused} refused, {accepted} decoded to valid state"
        );
        assert!(refused > 0);
    }

    // Arbitrary bytes.
    let mut rng = Rng::new(72);
    for _ in 0..5000 {
        let mut bytes = vec![0u8; rng.below(80) as usize];
        rng.fill(&mut bytes);
        let mut copy = receiver.clone();
        if copy.receive(&bytes).is_ok() {
            assert_valid(&fx, copy.world().unwrap());
        }
    }
}

#[test]
fn errors_name_the_field() {
    let fx = Fixture::new();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 8, Limits::DEFAULT).unwrap();
    let err = receiver.receive(&[1, 2]).unwrap_err();
    let ReceiveError::Decode(err) = err else {
        panic!("{err:?}")
    };
    assert_eq!(err.field, "snapshot.sequence");
    // One pickup at id 0 in a full snapshot: sequence (32 bits), epoch
    // (8), complete (1), no baseline (1), tick (64), a count of one (3), an id gap of zero (1),
    // the type (1), three positions (48) and the kind (3, largest legal 5).
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    world.begin(0);
    world.push(0, fx.pickup, &[0, 0, 0, 5]).unwrap();
    let mut out = [0u8; 64];
    let report = sender.encode(&world, &Everything, 64, &mut out).unwrap();
    let total_bits: usize = 32 + 8 + 1 + 1 + 64 + 3 + 1 + 1 + 48 + 3;
    assert_eq!(report.bytes, total_bits.div_ceil(8));
    let mut packet = out[..report.bytes].to_vec();
    for bit in total_bits - 3..total_bits {
        packet[bit / 8] |= 1 << (bit % 8);
    }
    let ReceiveError::Decode(err) = receiver.receive(&packet).unwrap_err() else {
        panic!()
    };
    assert_eq!(err.field, "field.value");
    assert!(matches!(
        err.kind,
        renew_net::codec::DecodeErrorKind::OutOfRange {
            value: 7,
            max: 5,
            ..
        }
    ));
}

#[test]
fn configuration_and_schema_are_checked() {
    let fx = Fixture::new();
    let bad = SenderConfig {
        history: 8,
        max_baseline_age: 8,
        ..SenderConfig::DEFAULT
    };
    assert!(SnapshotSender::new(0, &fx.schema, bad).is_err());
    assert!(SnapshotReceiver::new(&fx.schema, 1, Limits::DEFAULT).is_err());
    assert!(FieldSpec::new(0).is_err());
    assert!(FieldSpec::new(65).is_err());
    assert!(FieldSpec::new(8).unwrap().with_delta(8).is_err());
    assert!(FieldSpec::new(4).unwrap().with_max(16).is_err());
    let mut world = World::new(&fx.schema);
    world.begin(0);
    world.push(5, fx.pickup, &[0, 0, 0, 1]).unwrap();
    assert!(
        world.push(5, fx.pickup, &[0, 0, 0, 1]).is_err(),
        "ids ascend"
    );
    assert!(
        world.push(6, fx.pickup, &[0, 0, 0, 6]).is_err(),
        "kind max is 5"
    );
    assert!(world.push(6, fx.pickup, &[0, 0, 0]).is_err(), "field count");
    assert!(
        world.push(6, EntityType::new(9), &[]).is_err(),
        "unknown type"
    );
    // A world built against another schema is refused by the sender.
    let other = Schema::new();
    let mut sender = SnapshotSender::new(0, &other, SenderConfig::DEFAULT).unwrap();
    let mut out = [0u8; 64];
    assert!(sender.encode(&world, &Everything, 64, &mut out).is_err());
    // A budget smaller than a header is refused, not overrun.
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    assert!(sender.encode(&world, &Everything, 4, &mut out).is_err());
    let _: &dyn Interest = &Everything;
}

// ---------------------------------------------------------------- review regressions

/// m10: this module's error types have names no other module of the crate
/// uses, so glob imports of several modules do not clash.
#[test]
fn error_types_have_module_unique_names() {
    use renew_net::replicate::{ReplicateConfigError, SnapshotSendError};
    let fx = Fixture::new();
    let bad = SenderConfig {
        history: 1,
        ..SenderConfig::DEFAULT
    };
    let err: ReplicateConfigError = SnapshotSender::new(0, &fx.schema, bad).unwrap_err();
    assert_eq!(err.field, "history");
    let other = Schema::new();
    let mut sender = SnapshotSender::new(0, &other, SenderConfig::DEFAULT).unwrap();
    let world = World::new(&fx.schema);
    let mut out = [0u8; 64];
    let err: SnapshotSendError = sender
        .encode(&world, &Everything, 64, &mut out)
        .unwrap_err();
    assert_eq!(err, SnapshotSendError::SchemaMismatch);
}

/// m7: a sender recreated with a newer epoch (after a level change, say) is
/// accepted by a receiver that was kept, and stragglers from the old
/// sender cannot switch it back.
#[test]
fn a_recreated_sender_with_a_newer_epoch_is_accepted() {
    let fx = Fixture::new();
    let sim = Sim::new(8, 3);
    let mut world = World::new(&fx.schema);
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut out = [0u8; 1200];
    let mut old = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut straggler = Vec::new();
    for tick in 0..10 {
        sim.fill(&fx, &mut world, tick);
        let report = old.encode(&world, &Everything, 1200, &mut out).unwrap();
        let received = receiver.receive(&out[..report.bytes]).unwrap();
        old.ack(received.ack());
        straggler = out[..report.bytes].to_vec();
    }
    // The old sender writes one more delta that arrives after the switch.
    sim.fill(&fx, &mut world, 10);
    let late = old.encode(&world, &Everything, 1200, &mut out).unwrap();
    let late = out[..late.bytes].to_vec();

    let config = SenderConfig {
        epoch: 1,
        ..SenderConfig::DEFAULT
    };
    let mut new = SnapshotSender::new(0, &fx.schema, config).unwrap();
    let mut level = World::new(&fx.schema);
    level.begin(0);
    level.push(2, fx.pickup, &[1, 2, 3, 4]).unwrap();
    let report = new.encode(&level, &Everything, 1200, &mut out).unwrap();
    let received = receiver.receive(&out[..report.bytes]).unwrap();
    assert_eq!(received.sequence, 0);
    assert!(same_state(receiver.world().unwrap(), &level));
    new.ack(received.ack());

    // Old packets are refused and change nothing.
    let before = receiver.digest();
    assert!(matches!(
        receiver.receive(&straggler),
        Err(ReceiveError::Stale { .. })
    ));
    assert!(matches!(
        receiver.receive(&late),
        Err(ReceiveError::Stale { .. })
    ));
    assert_eq!(receiver.digest(), before);

    // The new sender carries on with deltas.
    level.begin(1);
    level.push(2, fx.pickup, &[1, 2, 3, 5]).unwrap();
    let report = new.encode(&level, &Everything, 1200, &mut out).unwrap();
    assert_eq!(report.baseline, Some(0));
    receiver.receive(&out[..report.bytes]).unwrap();
    assert!(same_state(receiver.world().unwrap(), &level));
}

/// M4: a mass despawn does not crowd out creations already in flight.
/// Every change of presence the client sees between two decoded views
/// must agree with the server at the newer view's tick: nothing the
/// server still holds vanishes, and nothing it removed comes back.
#[test]
fn removals_never_crowd_out_creations_in_flight() {
    let perfect = LinkConfig {
        latency_us: 3 * TICK_US,
        ..LinkConfig::PERFECT
    };
    for (name, link) in [
        ("3-tick link", perfect),
        ("lossy link", LinkConfig::lossy(50, 10, 10)),
    ] {
        let (vanished, reappeared) = despawn_wave(link);
        println!(
            "mass despawn under a 90-byte budget, {name}: {vanished} vanished, {reappeared} reappeared"
        );
        assert_eq!((vanished, reappeared), (0, 0), "{name}");
    }
}

/// Runs the despawn wave over `link`; returns the presence changes that
/// disagreed with the server.
fn despawn_wave(link: LinkConfig) -> (u32, u32) {
    let fx = Fixture::new();
    let mut path = Path::symmetric(link, 5);
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut server: Vec<World> = Vec::new();
    let mut out = [0u8; 1200];
    let mut previous: Option<World> = None;
    let (mut vanished, mut reappeared) = (0u32, 0u32);
    let mover = |i: u32| [u64::from(i), 7, u64::from(i), 0, 1, 2, 3, 0, 0, 0, 1];
    for tick in 0..240u64 {
        let now = tick * TICK_US;
        world.begin(tick);
        // Spawned just before the despawn wave, still in flight when it hits.
        for id in 10..30u32 {
            let born = if id < 20 { 58 } else { 59 };
            if tick >= born {
                world.push(id, fx.mover, &mover(id)).unwrap();
            }
        }
        if tick < 60 {
            for id in 1000..1300u32 {
                world
                    .push(id, fx.pickup, &[u64::from(id), 1, 2, 3])
                    .unwrap();
            }
        }
        server.push(world.clone());
        let budget = if tick < 40 { 1200 } else { 90 };
        let report = sender
            .encode(&world, &Everything, budget, &mut out)
            .unwrap();
        assert!(report.bytes <= budget);
        path.a_to_b.send(now, &out[..report.bytes]);
        for packet in path.a_to_b.arrivals(now) {
            let Ok(received) = receiver.receive(&packet) else {
                continue;
            };
            path.b_to_a.send(now, &received.ack().to_le_bytes());
            let view = receiver.world().unwrap().clone();
            let truth = &server[received.tick as usize];
            if let Some(before) = &previous {
                for e in before.iter() {
                    if view.get(e.id).is_none() && truth.get(e.id).is_some() {
                        vanished += 1;
                    }
                }
                for e in view.iter() {
                    if before.get(e.id).is_none() && truth.get(e.id).is_none() {
                        reappeared += 1;
                    }
                }
            }
            previous = Some(view);
        }
        for ack in path.b_to_a.arrivals(now) {
            sender.ack(u32::from_le_bytes(ack.try_into().unwrap()));
        }
    }
    assert!(same_state(receiver.world().unwrap(), &world), "converged");
    (vanished, reappeared)
}

/// m6: the receiver names the entities each snapshot created and removed
/// on the client, relative to the view before it, so a client can spawn
/// and destroy objects without diffing worlds itself. A creation resent
/// while in flight is not reported twice.
#[test]
fn the_receiver_reports_created_and_removed_ids() {
    let fx = Fixture::new();
    let link = LinkConfig {
        latency_us: 3 * TICK_US,
        ..LinkConfig::PERFECT
    };
    let mut path = Path::symmetric(link, 9);
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    let mut spawned: Vec<(u64, u32)> = Vec::new();
    let mut despawned: Vec<(u64, u32)> = Vec::new();
    for tick in 0..60u64 {
        let now = tick * TICK_US;
        world.begin(tick);
        world.push(1, fx.pickup, &[1, 1, 1, 1]).unwrap();
        if (10..30).contains(&tick) {
            world.push(5, fx.pickup, &[5, 5, 5, 5]).unwrap();
        }
        // Entity 9 changes type at tick 40: one removal and one creation.
        let nine = if tick < 40 { fx.pickup } else { fx.mover };
        let values: &[u64] = if tick < 40 {
            &[9, 9, 9, 1]
        } else {
            &[9, 9, 9, 0, 1, 2, 3, 0, 0, 0, 1]
        };
        world.push(9, nine, values).unwrap();
        let report = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
        path.a_to_b.send(now, &out[..report.bytes]);
        for packet in path.a_to_b.arrivals(now) {
            let received = receiver.receive(&packet).unwrap();
            path.b_to_a.send(now, &received.ack().to_le_bytes());
            spawned.extend(receiver.created_ids().iter().map(|&id| (received.tick, id)));
            despawned.extend(receiver.removed_ids().iter().map(|&id| (received.tick, id)));
        }
        for ack in path.b_to_a.arrivals(now) {
            sender.ack(u32::from_le_bytes(ack.try_into().unwrap()));
        }
    }
    assert_eq!(spawned, vec![(0, 1), (0, 9), (10, 5), (40, 9)]);
    assert_eq!(despawned, vec![(30, 5), (40, 9)]);
}

/// M5: one playback clock per connection, fed by every snapshot, and one
/// sample track per entity read on it. Two entities moving together are
/// drawn at the same time however often each is written, and a track
/// pruned against the shared clock keeps the samples that clock needs.
#[test]
fn entities_on_one_clock_are_drawn_at_one_time() {
    let mut rng = Rng::new(81);
    let config = InterpolationConfig::new(TICK_US);
    let mut clock = PlaybackClock::new(config).unwrap();
    let mut every_tick = SampleTrack::<Fixed>::new(64).unwrap();
    let mut every_fourth = SampleTrack::<Fixed>::new(64).unwrap();
    // Snapshots every tick with 0..20 ms of jitter; the second entity is
    // written only every fourth tick (a budget at work), so its samples
    // are sparser and arrive with different jitter.
    let mut pending: Vec<(u64, u64)> = (0..1200u64)
        .map(|tick| (tick * TICK_US + 40_000 + rng.below(20_001), tick))
        .collect();
    pending.sort_unstable();
    let mut next = 0;
    let (mut frames, mut together) = (0, 0);
    let mut now = 0;
    while now < 1200 * TICK_US {
        while next < pending.len() && pending[next].0 <= now {
            let (arrival, tick) = pending[next];
            clock.arrive(tick, arrival);
            let position = Fixed::from_int(tick as i32);
            every_tick.push(tick, position);
            if tick % 4 == 0 {
                every_fourth.push(tick, position);
            }
            next += 1;
        }
        clock.advance(now);
        every_tick.prune(&clock);
        every_fourth.prune(&clock);
        if now > 2_000_000 {
            let a = every_tick.sample(&clock).unwrap();
            let b = every_fourth.sample(&clock).unwrap();
            frames += 1;
            // Linear motion extrapolates exactly too, so any frame where
            // neither track holds must agree.
            if a.kind != SampleKind::Held && b.kind != SampleKind::Held {
                // The blend fraction has 16 bits, so a sample four ticks
                // apart may round a few raw units differently; two clocks
                // would put the entities whole ticks apart.
                assert!(
                    (a.value - b.value).abs() <= Fixed::from_bits(8),
                    "drawn apart: {} and {}",
                    a.value,
                    b.value
                );
                together += 1;
            }
        }
        now += 4_167;
    }
    assert!(
        together * 100 > frames * 95,
        "{together} of {frames} frames interpolated"
    );
    assert!(every_fourth.len() <= 4, "pruned against the shared clock");
}

/// M5 follow-on: with one track per entity keyed by `since`, an entity
/// that stops must be drawn at its stopping point, not extrapolated past
/// it and held there. A snapshot that deferred nothing stamps every
/// entity with its own tick, so a stopped entity keeps getting samples.
#[test]
fn a_stopped_entity_is_drawn_where_it_stopped() {
    for latency_ticks in [0, 3] {
        let (drawn, drawn_max) = stop_and_draw(latency_ticks);
        assert_eq!(
            drawn,
            Fixed::from_int(59),
            "drawn where it stopped, {latency_ticks}-tick link"
        );
        assert_eq!(
            drawn_max,
            Fixed::from_int(59),
            "never past it, {latency_ticks}-tick link"
        );
    }
}

/// Moves an entity for 60 ticks, stops it, and returns where the client
/// last drew it and the furthest it ever drew it.
fn stop_and_draw(latency_ticks: u64) -> (Fixed, Fixed) {
    let fx = Fixture::new();
    let link = LinkConfig {
        latency_us: latency_ticks * TICK_US,
        ..LinkConfig::PERFECT
    };
    let mut path = Path::symmetric(link, 13);
    let mut sender = SnapshotSender::new(0, &fx.schema, SenderConfig::DEFAULT).unwrap();
    let mut receiver = SnapshotReceiver::new(&fx.schema, 32, Limits::DEFAULT).unwrap();
    let mut clock = PlaybackClock::new(InterpolationConfig::new(TICK_US)).unwrap();
    let mut track = SampleTrack::<Fixed>::new(64).unwrap();
    let mut world = World::new(&fx.schema);
    let mut out = [0u8; 1200];
    let mut drawn_max = Fixed::ZERO;
    let mut drawn = Fixed::ZERO;
    let mut now = 0u64;
    for tick in 0..120u64 {
        let x = tick.min(59);
        world.begin(tick);
        world
            .push(3, fx.mover, &[x, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        let report = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
        path.a_to_b.send(tick * TICK_US, &out[..report.bytes]);
        // Four frames per tick on the client.
        for _ in 0..4 {
            for packet in path.a_to_b.arrivals(now) {
                let received = receiver.receive(&packet).unwrap();
                path.b_to_a.send(now, &received.ack().to_le_bytes());
                clock.arrive(received.tick, now);
                for e in receiver.world().unwrap().iter() {
                    track.push(e.since, Fixed::from_int(e.values[0] as i32));
                }
            }
            for ack in path.b_to_a.arrivals(now) {
                sender.ack(u32::from_le_bytes(ack.try_into().unwrap()));
            }
            clock.advance(now);
            track.prune(&clock);
            if let Some(sample) = track.sample(&clock) {
                drawn = sample.value;
                drawn_max = drawn_max.max(drawn);
            }
            now += TICK_US / 4;
        }
    }
    (drawn, drawn_max)
}

/// m8: the server's per-tick cost with many clients. Run in release:
/// `cargo test --release -p renew-net --test replicate -- --ignored --nocapture encode_cost`.
#[test]
#[ignore = "a timing measurement; run in release by hand"]
fn encode_cost_scales_with_what_changes() {
    for (label, moving_ppm) in [("nothing changing", 0u32), ("a tenth changing", 100_000)] {
        let per_tick = encode_cost(moving_ppm);
        println!(
            "64 clients x 4096 entities, {label} per tick: {:.2} ms per server tick",
            per_tick * 1000.0
        );
    }
}

/// Seconds per server tick to encode for 64 clients, 4096 entities, with
/// each entity moving with probability `moving_ppm` per tick.
#[allow(
    clippy::disallowed_methods,
    reason = "a measurement harness reads the wall clock; the code it measures does not"
)]
fn encode_cost(moving_ppm: u32) -> f64 {
    const CLIENTS: u32 = 64;
    const ENTITIES: u32 = 4096;
    let fx = Fixture::new();
    let mut senders: Vec<SnapshotSender> = (0..CLIENTS)
        .map(|client| SnapshotSender::new(client, &fx.schema, SenderConfig::DEFAULT).unwrap())
        .collect();
    let mut world = World::with_capacity(&fx.schema, ENTITIES as usize, ENTITIES as usize * 11);
    let mut out = [0u8; 1200];
    let mut rng = Rng::new(91);
    let mut x: Vec<u64> = (0..ENTITIES).map(|i| u64::from(i) * 8).collect();
    let mut measured = std::time::Duration::ZERO;
    let (warm, ticks) = (400u64, 120u64);
    for tick in 0..warm + ticks {
        for value in &mut x {
            if tick >= warm && rng.chance(moving_ppm) {
                *value = (*value + 1) & 0xF_FFFF;
            }
        }
        world.begin(tick);
        for (i, &value) in x.iter().enumerate() {
            let id = i as u32;
            if id.is_multiple_of(4) {
                world
                    .push(id, fx.mover, &[value, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
                    .unwrap();
            } else {
                world
                    .push(id, fx.pickup, &[value & 0xFFFF, 1, 2, 3])
                    .unwrap();
            }
        }
        let start = std::time::Instant::now();
        for sender in &mut senders {
            let report = sender.encode(&world, &Everything, 1200, &mut out).unwrap();
            sender.ack(report.sequence);
        }
        if tick >= warm {
            measured += start.elapsed();
        }
    }
    assert!(
        senders
            .iter()
            .all(|s| s.sent_view(s.next_sequence() - 1).unwrap().len() == ENTITIES as usize)
    );
    measured.as_secs_f64() / ticks as f64
}

#[test]
fn the_clock_snaps_to_the_target_after_a_large_gap_and_forgets_the_session() {
    use renew_net::replicate::Pushed;
    let config = InterpolationConfig {
        jitter_factor: Fixed::ZERO,
        capacity: 2,
        ..InterpolationConfig::new(1_000)
    };
    let mut buffer = InterpolationBuffer::new(config).unwrap();
    let empty = buffer.clock().digest();
    assert_eq!(buffer.config().tick_us, 1_000);
    assert!(buffer.is_empty());
    assert_eq!(buffer.push(10, Fixed::ONE, 20), Pushed::Newest);
    assert_eq!(buffer.push(10, Fixed::ZERO, 21), Pushed::Duplicate);
    assert_eq!(buffer.push(401, Fixed::ONE, 22), Pushed::Newest);
    assert_eq!(buffer.len(), 2);
    assert_eq!(buffer.track().newest_tick(), Some(401));
    assert_eq!(buffer.clock().newest_tick(), 401);
    assert_eq!(buffer.render_time_us(), 399_000);
    assert_eq!(buffer.rate_ppm(), 1_000_000);
    assert_ne!(buffer.clock().digest(), empty);
    buffer.clear();
    assert!(buffer.is_empty());
    assert_eq!(buffer.track().newest_tick(), None);
    assert!(buffer.sample().is_none());
    assert_eq!(buffer.clock().digest(), empty);
    assert_eq!(buffer.clock().newest_tick(), 0);
}

#[test]
fn the_track_preserves_recent_samples_and_blends_each_component() {
    use renew_fixed::Vec2;
    use renew_net::replicate::Pushed;
    let clock = PlaybackClock::new(InterpolationConfig::new(100)).unwrap();
    let mut track = SampleTrack::new(2).unwrap();
    let x = Vec2::new(Fixed::ONE, Fixed::ZERO);
    let y = Vec2::new(Fixed::ZERO, Fixed::ONE);
    let half = Fixed::from_ratio(1, 2);
    let empty = track.digest();
    assert_eq!(track.push(1, [x, y]).to_string(), "newest");
    assert_eq!(track.push(3, [y, x]), Pushed::Newest);
    assert_eq!(track.push(2, [x, y]).to_string(), "late");
    let held = track.digest();
    assert_ne!(held, empty);
    assert_eq!(track.push(1, [y, x]).to_string(), "too old");
    assert_eq!(track.push(2, [y, x]).to_string(), "duplicate");
    assert_eq!(track.digest(), held);
    assert_eq!(track.sample_at(&clock, 0).unwrap().value, [x, y]);
    assert_eq!(
        track.sample_at(&clock, 250).unwrap().value,
        [Vec2::new(half, half); 2]
    );
    track.clear();
    assert_eq!(track.digest(), empty);

    let mut positions = SampleTrack::new(2).unwrap();
    let before = positions.digest();
    positions.push(1, Vec3::Y);
    assert_ne!(positions.digest(), before);
    let mut rotations = SampleTrack::new(2).unwrap();
    rotations.push(1, Quat::IDENTITY);
    let digest = rotations.digest();
    rotations.clear();
    rotations.push(1, Quat::from_axis_angle(Vec3::Y, Angle::from_bits(1 << 30)));
    assert_ne!(rotations.digest(), digest);
}

#[test]
fn invalid_playback_parameters_name_the_setting() {
    let c = InterpolationConfig::new(100);
    for (name, config) in [
        ("tick_us", InterpolationConfig::new(0)),
        ("capacity", InterpolationConfig { capacity: 1, ..c }),
        (
            "min_delay_us",
            InterpolationConfig {
                max_delay_us: 1,
                ..c
            },
        ),
        (
            "jitter_factor",
            InterpolationConfig {
                jitter_factor: Fixed::from_int(-1),
                ..c
            },
        ),
        (
            "max_dilation_ppm",
            InterpolationConfig {
                max_dilation_ppm: 1_000_000,
                ..c
            },
        ),
        (
            "convergence_us",
            InterpolationConfig {
                convergence_us: 0,
                ..c
            },
        ),
    ] {
        let err = PlaybackClock::new(config).err().unwrap();
        assert_eq!(err.field, name);
        assert!(err.to_string().starts_with(name));
    }
    assert_eq!(
        SampleTrack::<Fixed>::new(4097).err().unwrap().field,
        "capacity"
    );
}

#[test]
fn quantizer_limits_and_vector_order_are_preserved() {
    use renew_net::replicate::field_to_signed;
    let z = Fixed::ZERO;
    let v = Fixed::ONE;
    let range = RangeQuantizer::new(z, v, 10).unwrap();
    assert_eq!(range.bits(), 10);
    let axis = SignedQuantizer::new(v, 10).unwrap();
    assert_eq!(axis.limit(), v);
    assert_eq!(field_to_signed(1, 0), 0);
    assert_eq!(UnitVec3Quantizer::new(9).unwrap().bits(), 9);
    assert!(
        QuatQuantizer::new(12).unwrap().max_component_error()
            < QuatQuantizer::new(8).unwrap().max_component_error()
    );
    assert!(
        SignedQuantizer::new(v, 1)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
    assert!(
        SignedQuantizer::new(z, 2)
            .unwrap_err()
            .to_string()
            .contains("empty")
    );
    assert!(
        SignedQuantizer::new(Fixed::EPSILON, 3)
            .unwrap_err()
            .to_string()
            .contains("finer")
    );
    let q = Vec3Quantizer::uniform(range);
    assert_eq!(
        q.dequantize([0, 512, 1023]),
        Vec3::new(z, range.dequantize(512), v)
    );
}

#[test]
fn schema_and_world_refusals_do_not_mutate_their_targets() {
    use renew_net::replicate::{MAX_FIELDS, MAX_TYPES};
    let mut schema = Schema::default();
    let f = FieldSpec::new(3).unwrap();
    assert!(
        FieldSpec::new(0)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
    assert!(
        f.with_delta(3)
            .unwrap_err()
            .to_string()
            .contains("narrower")
    );
    assert!(
        f.with_max(8)
            .unwrap_err()
            .to_string()
            .contains("does not fit")
    );
    assert!(
        schema
            .add_type(&[f; MAX_FIELDS + 1])
            .unwrap_err()
            .to_string()
            .contains("65 fields")
    );
    assert_eq!(schema.type_count(), 0);
    let ty = schema.add_type(&[f]).unwrap();
    let mut world = World::new(&schema);
    assert!(world.is_empty());
    let before = world.digest();
    assert!(
        world
            .push(5, EntityType::new(7), &[])
            .unwrap_err()
            .to_string()
            .contains("type 7")
    );
    assert!(
        world
            .push(5, ty, &[])
            .unwrap_err()
            .to_string()
            .contains("0 values")
    );
    assert!(
        world
            .push(5, ty, &[8])
            .unwrap_err()
            .to_string()
            .contains("largest 7")
    );
    assert_eq!(world.digest(), before);
    world.push(5, ty, &[7]).unwrap();
    assert!(!world.is_empty());
    let held = world.digest();
    assert_ne!(held, before);
    assert!(
        world
            .push(4, ty, &[7])
            .unwrap_err()
            .to_string()
            .contains("after entity 5")
    );
    assert_eq!(world.digest(), held);
    for _ in 1..MAX_TYPES {
        schema.add_type(&[f]).unwrap();
    }
    assert!(
        schema
            .add_type(&[f])
            .unwrap_err()
            .to_string()
            .contains("256 types")
    );
    assert_eq!(schema.type_count(), MAX_TYPES);
}

#[test]
fn expired_baselines_and_resets_force_complete_snapshots() {
    use renew_net::replicate::SnapshotSendError;
    let mut schema = Schema::default();
    let ty = schema.add_type(&[FieldSpec::new(4).unwrap()]).unwrap();
    let mut world = World::new(&schema);
    world.begin(20);
    world.push(1, ty, &[3]).unwrap();
    let mut tx = SnapshotSender::new(
        7,
        &schema,
        SenderConfig {
            max_baseline_age: 1,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut rx = SnapshotReceiver::new(&schema, 3, Limits::default()).unwrap();
    let mut bytes = [0; 200];
    assert_eq!(tx.client(), 7);
    assert_eq!(tx.acked(), None);
    let sent = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    let packet = &bytes[..sent.bytes];
    rx.receive(packet).unwrap();
    assert!(
        rx.receive(packet)
            .unwrap_err()
            .to_string()
            .contains("not newer")
    );
    assert_eq!(rx.newest_sequence(), Some(0));
    assert_eq!(rx.epoch(), Some(0));
    assert_eq!(rx.created_ids(), &[1]);
    assert_eq!(tx.ack(sent.sequence), AckOutcome::Advanced);
    world.begin(19);
    let e = tx.encode(&world, &Everything, 200, &mut bytes).unwrap_err();
    assert_eq!(
        e,
        SnapshotSendError::TickBackwards {
            tick: 19,
            baseline: 20
        }
    );
    assert!(e.to_string().contains("older"));
    assert_eq!(tx.next_sequence(), 1);
    world.begin(21);
    let delta = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    assert_eq!(delta.baseline, Some(0));
    rx.reset();
    assert_eq!(rx.newest_sequence(), None);
    assert_eq!(rx.epoch(), None);
    assert_eq!(rx.created_ids(), []);
    assert!(
        rx.receive(&bytes[..delta.bytes])
            .unwrap_err()
            .to_string()
            .contains("not held")
    );
    let full = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    assert_eq!(full.baseline, None);
    rx.receive(&bytes[..full.bytes]).unwrap();
    tx.reset();
    assert_eq!(tx.acked(), None);
    assert_eq!(tx.ack(full.sequence), AckOutcome::Unknown);
    assert_eq!(tx.next_sequence(), 3);
}

#[test]
fn a_receiver_refuses_impossible_snapshots_without_losing_the_newest_world() {
    let schema = Schema::new();
    let mut world = World::new(&schema);
    let mut tx = SnapshotSender::new(1, &schema, SenderConfig::default()).unwrap();
    let mut rx = SnapshotReceiver::new(&schema, 2, Limits::default()).unwrap();
    let mut bytes = [0; 200];
    assert!(
        rx.receive(&[0; 1201])
            .unwrap_err()
            .to_string()
            .contains("snapshot.length")
    );
    // Sequence zero, epoch zero, has-baseline bit and age prefix set.
    assert!(
        rx.receive(&[0, 0, 0, 0, 0, 6])
            .unwrap_err()
            .to_string()
            .contains("snapshot.baseline_age")
    );
    world.begin(9);
    let report = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    rx.receive(&bytes[..report.bytes]).unwrap();
    world.begin(8);
    let report = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    assert!(
        rx.receive(&bytes[..report.bytes])
            .unwrap_err()
            .to_string()
            .contains("snapshot.tick")
    );
    assert_eq!(rx.newest_sequence(), Some(0));
}

#[test]
fn replication_limits_guard_both_construction_and_updates() {
    use renew_net::codec::EncodeError;
    use renew_net::replicate::SnapshotSendError;
    let mut schema = Schema::new();
    let ty = schema.add_type(&[FieldSpec::new(4).unwrap()]).unwrap();
    for (field, limits) in [
        (
            "max_entities",
            Limits {
                max_entities: 0,
                ..Limits::default()
            },
        ),
        (
            "max_bytes",
            Limits {
                max_bytes: 15,
                ..Limits::default()
            },
        ),
    ] {
        assert_eq!(
            SnapshotReceiver::new(&schema, 2, limits)
                .err()
                .unwrap()
                .field,
            field
        );
    }
    let mut tx = SnapshotSender::new(
        1,
        &schema,
        SenderConfig {
            limits: Limits {
                max_entities: 1,
                ..Limits::default()
            },
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut world = World::new(&schema);
    let mut bytes = [0; 200];
    let wrong = World::new(&Schema::new());
    assert!(
        tx.encode(&wrong, &Everything, 200, &mut bytes)
            .unwrap_err()
            .to_string()
            .contains("different schema")
    );
    assert!(
        tx.encode(&world, &Everything, 1, &mut bytes)
            .unwrap_err()
            .to_string()
            .contains("budget")
    );
    assert!(
        SnapshotSendError::SequenceExhausted
            .to_string()
            .contains("exhausted")
    );
    let err = EncodeError {
        needed: 7,
        available: 4,
    };
    assert_eq!(SnapshotSendError::from(err).to_string(), err.to_string());
    world.push(4, ty, &[7]).unwrap();
    let full = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    tx.ack(full.sequence);
    world.push(5, ty, &[4]).unwrap();
    let held = tx.digest();
    let sent = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    assert_eq!(tx.sent_view(sent.sequence).unwrap().len(), 1);
    assert_ne!(tx.digest(), held);
}

#[test]
fn an_entity_limit_applies_to_the_result_not_just_the_delta() {
    let mut schema = Schema::new();
    let ty = schema.add_type(&[FieldSpec::new(4).unwrap()]).unwrap();
    let mut world = World::new(&schema);
    let mut tx = SnapshotSender::new(1, &schema, SenderConfig::default()).unwrap();
    let mut rx = SnapshotReceiver::new(
        &schema,
        3,
        Limits {
            max_entities: 1,
            ..Limits::default()
        },
    )
    .unwrap();
    let mut bytes = [0; 200];
    world.push(1, ty, &[7]).unwrap();
    let full = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    rx.receive(&bytes[..full.bytes]).unwrap();
    tx.ack(full.sequence);
    world.push(2, ty, &[7]).unwrap();
    let delta = tx.encode(&world, &Everything, 200, &mut bytes).unwrap();
    assert_eq!(delta.written, 1);
    let err = rx.receive(&bytes[..delta.bytes]).unwrap_err();
    assert!(err.to_string().contains("snapshot.entities"));
    assert_eq!(rx.newest_sequence(), Some(0));
}
