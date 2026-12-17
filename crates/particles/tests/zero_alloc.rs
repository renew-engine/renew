//! Mechanical enforcement of the crate's allocation contract: after
//! construction, the steady state — burst, shaped burst, emitter, step
//! with a spin,
//! pack, view — performs no
//! heap allocation through the global allocator.
//!
//! Shipped with the crate's first commit rather than after it, because
//! a gate that arrives later measures whatever the code has grown into
//! rather than what it promised; the register records exactly that
//! lesson from a sibling crate. Non-vacuous by construction: the
//! measured window works a pool that is genuinely alive, and the test
//! asserts so.

use renew_memory::{CountingAllocator, counters};
use renew_particles::{
    EffectDesc, Emitter, INSTANCE_STRIDE, ParticleSystem, Seed, Shape, StreamId, VelocityCone,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The counters are process-wide, so the two gates take turns: one
/// test's set-up must not land in the other's measured window.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn the_steady_state_allocates_nothing() {
    let _turn = exclusive();
    let desc = EffectDesc {
        capacity: 256,
        lifetime: (0.2, 0.6),
        velocity: VelocityCone {
            axis: [0.0, 1.0, 0.0],
            spread: 0.75,
            speed: (1.0, 4.0),
        },
        gravity: [0.0, -9.8, 0.0],
        drag_per_step: 0.97,
        size: (0.3, 0.02),
        color: ([1.0, 0.9, 0.5, 1.0], [0.1, 0.05, 0.02, 0.0]),
        tile: [0.0, 0.0, 1.0, 1.0],
        // A turning effect, so the angle draws and the spin integration
        // are inside the window too.
        angle: (0.0, 0.25),
        spin: (-1.0, 1.0),
    };
    // Everything that may allocate happens out here: the pool and the
    // packing buffer, once.
    let mut system = ParticleSystem::new(
        &desc,
        Seed::from_u64(20_260_811),
        StreamId::from_name("gate"),
    );
    let mut bytes = vec![0u8; desc.capacity as usize * INSTANCE_STRIDE];
    // An emitter is a value with two floats; nothing in it can allocate,
    // and the window proves it.
    let mut emitter = Emitter::new(240.0);

    // Warmup: reach a steady mix of spawning, aging and dying.
    for round in 0u8..8 {
        system.burst([f32::from(round), 0.0, 0.0], 24);
        for _ in 0..8 {
            system.step(1.0 / 60.0);
        }
        system.write_instances(&mut bytes);
    }

    let verdict = counters::quiet_window(5, || {
        for round in 0u8..16 {
            system.burst([f32::from(round), 0.5, 0.0], 24);
            // A shaped burst at the rate the emitter says is due: four
            // per step at 240 per second, drawn from a box.
            let due = emitter.advance(1.0 / 60.0);
            assert_eq!(due, 4, "the emitter must ask for something in the window");
            system.burst_in(
                Shape::Box {
                    min: [0.0, 0.0, 0.0],
                    max: [1.0, 1.0, 0.5],
                },
                [0.0, 1.0, 0.0],
                due,
            );
            for _ in 0..8 {
                system.step(1.0 / 60.0);
            }
            let live = system.write_instances(&mut bytes);
            // The window must measure real work: a pool that emptied
            // would pass vacuously, packing nothing.
            assert!(
                live > 0,
                "the measured window went vacuous at round {round}"
            );
            // The view inside the window too: a walk that folds every
            // size into a sum, fenced so nothing folds the walk away,
            // and asserted positive so the walk provably visited a
            // live particle.
            let total: f32 = system
                .particles()
                .map(|particle| std::hint::black_box(particle).size)
                .sum();
            let total = std::hint::black_box(total);
            // And every rotation, the same way: the spin integrates in the
            // window and the view reads it back without allocating.
            let turned: f32 = system
                .particles()
                .map(|particle| std::hint::black_box(particle).rotation)
                .sum();
            assert!(
                std::hint::black_box(turned).is_finite(),
                "the rotations went non-finite at round {round}"
            );
            assert!(
                total.is_finite() && total > 0.0,
                "the view walked nothing at round {round}"
            );
        }
    });
    if let Err(activity) = verdict {
        panic!("the particle steady state was loud in every window (last: {activity})");
    }
}

/// The effects system's half of the same contract: once instances
/// exist and the pools have grown to their working size, stepping
/// effects (spawning, forces, collision, sub-emitters, trails,
/// ribbons), respawning pooled one-shots, and packing a frame for
/// drawing allocate nothing.
#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn the_effects_steady_state_allocates_nothing() {
    use renew_math::{Quat, Vec3};
    use renew_particles::{
        EffectInstance, EffectPlayer, Environment, PackLimits, Packer, PlayMode, RibbonPool,
        ViewParams, Wind, library,
    };
    let _turn = exclusive();

    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        wind: Wind::Uniform(Vec3::new(0.4, 0.0, 0.1)),
        ..Environment::default()
    };
    let mut fire = EffectInstance::new(&library::fire(), Seed::from_u64(1));
    let mut rain = EffectInstance::new(&library::rain(), Seed::from_u64(2));
    let mut tyre = EffectInstance::new(&library::tyre_smoke(), Seed::from_u64(3));
    let mut player = EffectPlayer::new(Seed::from_u64(4));
    let sparks = player.register(&library::sparks());
    player.reserve(sparks, 4);
    let mut skids = RibbonPool::new(&library::skid_mark(), 4);
    let skid = skids.acquire().expect("a free ribbon");
    let mut packer = Packer::new(&PackLimits::default());
    let view = ViewParams::look_at(
        Vec3::new(0.0, 2.0, 8.0),
        Vec3::new(0.0, 1.0, 0.0),
        1.0,
        0.1,
        200.0,
        [1280.0, 720.0],
    );

    let mut time = 0.0f32;
    let mut frames = 0u32;
    let mut frame = |time: &mut f32, frames: &mut u32, records: &mut u32| {
        let dt = 1.0 / 60.0;
        *time += dt;
        let at = Vec3::new(time.sin() * 4.0, 0.0, time.cos() * 4.0);
        tyre.set_transform(at, Quat::IDENTITY);
        fire.update(dt, &environment);
        rain.update(dt, &environment);
        tyre.update(dt, &environment);
        if let Some(ribbon) = skids.get_mut(skid) {
            ribbon.push(at + Vec3::X);
        }
        skids.update(dt);
        // A pooled one-shot every few frames: instances are reused.
        *frames += 1;
        if frames.is_multiple_of(20) {
            let _ = player.spawn(sparks, at, Quat::IDENTITY, PlayMode::OneShot);
        }
        player.update(dt, &environment);
        packer.begin(&view);
        packer.add_instance(&fire);
        packer.add_instance(&rain);
        packer.add_instance(&tyre);
        packer.add_player(&player);
        packer.add_ribbon_pool(&skids);
        let tally = packer.stats();
        *records = tally.particles + tally.ribbon_segments;
    };

    // Warmup: every pool reaches its working population.
    let mut records = 0;
    for _ in 0..240 {
        frame(&mut time, &mut frames, &mut records);
    }
    let verdict = counters::quiet_window(5, || {
        for _ in 0..120 {
            frame(&mut time, &mut frames, &mut records);
            assert!(
                records > 500,
                "the measured window went vacuous: {records} records"
            );
        }
    });
    if let Err(activity) = verdict {
        panic!("the effects steady state was loud in every window (last: {activity})");
    }
}
